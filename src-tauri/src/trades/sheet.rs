//! Read a workbook (.xls/.xlsx) or CSV into plain string grids so the trade
//! parsers stay format-agnostic. Numbers keep their printed shape (no
//! scientific notation, integers without a trailing `.0`); date cells become
//! ISO `yyyy-mm-dd`.

use std::io::Cursor;
use std::path::Path;

use calamine::{Data, Reader};

use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}

/// Read every sheet of the file into string grids. CSVs become a single
/// sheet named after the file.
pub fn read_sheets(path: &Path, bytes: &[u8]) -> Result<Vec<Sheet>> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "csv" | "txt" | "tsv" => read_csv(path, bytes),
        _ => read_workbook(path, bytes),
    }
}

fn read_csv(path: &Path, bytes: &[u8]) -> Result<Vec<Sheet>> {
    let text = String::from_utf8_lossy(bytes);
    let delim = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tsv")) {
        b'\t'
    } else {
        b','
    };
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim)
        .from_reader(text.as_bytes());
    let mut rows = Vec::new();
    for rec in rdr.records() {
        let rec = rec?;
        rows.push(rec.iter().map(|c| c.trim().to_string()).collect());
    }
    let name = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "csv".into());
    Ok(vec![Sheet { name, rows }])
}

fn read_workbook(path: &Path, bytes: &[u8]) -> Result<Vec<Sheet>> {
    let cursor = Cursor::new(bytes.to_vec());
    let mut wb = calamine::open_workbook_auto_from_rs(cursor).map_err(|e| {
        Error::InvalidInput(format!("{}: cannot read workbook: {e}", path.display()))
    })?;
    let names = wb.sheet_names().to_vec();
    let mut sheets = Vec::with_capacity(names.len());
    for name in names {
        let range = wb
            .worksheet_range(&name)
            .map_err(|e| Error::InvalidInput(format!("{}: sheet {name}: {e}", path.display())))?;
        let rows = range
            .rows()
            .map(|row| row.iter().map(cell_to_string).collect())
            .collect();
        sheets.push(Sheet { name, rows });
    }
    Ok(sheets)
}

fn cell_to_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_string(),
        Data::Float(f) => format_number(*f),
        Data::Int(i) => i.to_string(),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => match dt.as_datetime() {
            Some(ndt) => ndt.date().format("%Y-%m-%d").to_string(),
            None => format_number(dt.as_f64()),
        },
        Data::DateTimeIso(s) => s.split('T').next().unwrap_or(s).to_string(),
        Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#ERR:{e:?}"),
    }
}

/// Format a float the way the document printed it: integers plainly, decimals
/// without float noise (up to 6 significant decimals, trailing zeros trimmed).
fn format_number(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        return format!("{}", f as i64);
    }
    let s = format!("{f:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting() {
        assert_eq!(format_number(4065.0), "4065");
        assert_eq!(format_number(73.74), "73.74");
        assert_eq!(format_number(1206420099993429.0), "1206420099993429");
        assert_eq!(format_number(-16187.5), "-16187.5");
    }

    #[test]
    fn csv_becomes_single_sheet() {
        let sheets =
            read_sheets(Path::new("report.csv"), b"a,b\n1,2\n").unwrap();
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].rows, vec![vec!["a", "b"], vec!["1", "2"]]);
    }
}
