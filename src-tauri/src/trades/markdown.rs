//! Minimal Markdown block splitter for docling-converted contract notes.
//!
//! Docling emits GitHub-style pipe tables (with a `|---|` separator row) for
//! the structured regions and plain lines for everything else. We only need
//! two block kinds: tables (as string grids) and single text lines. HTML
//! entities are unescaped; `<!-- ... -->` image/comment markers are dropped.

/// A parsed markdown block: a pipe table (rows of trimmed cells) or one line
/// of free text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Table(Vec<Vec<String>>),
    Text(String),
}

/// Split markdown into tables and text lines. Separator rows (`|---|:--:|`)
/// are dropped; blank lines and HTML comments are skipped.
pub fn parse_blocks(md: &str) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();

    for raw in md.lines() {
        let line = raw.trim();
        if is_table_row(line) {
            if !is_separator_row(line) {
                table.push(split_row(line));
            }
            continue;
        }
        // Not a table line — flush any table in progress.
        if !table.is_empty() {
            blocks.push(MdBlock::Table(std::mem::take(&mut table)));
        }
        let text = clean_text(line);
        if !text.is_empty() {
            blocks.push(MdBlock::Text(text));
        }
    }
    if !table.is_empty() {
        blocks.push(MdBlock::Table(table));
    }
    blocks
}

/// Unescape the HTML entities docling emits.
pub fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn is_table_row(line: &str) -> bool {
    line.starts_with('|') && line.ends_with('|') && line.len() >= 2
}

/// A separator row is all `-`, `:`, space, and `|` (e.g. `|---|:--:|`).
fn is_separator_row(line: &str) -> bool {
    line.chars().all(|c| matches!(c, '-' | ':' | '|' | ' '))
}

fn split_row(line: &str) -> Vec<String> {
    // Trim the leading/trailing pipes, then split; interior empty cells stay.
    let inner = &line[1..line.len() - 1];
    inner.split('|').map(|c| unescape(c.trim())).collect()
}

/// Strip a leading `#` heading marker and drop `<!-- ... -->` markers.
fn clean_text(line: &str) -> String {
    if line.starts_with("<!--") {
        return String::new();
    }
    let stripped = line.trim_start_matches('#').trim();
    unescape(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_tables_and_text() {
        let md = "\
# Heading

Some line

| A | B |
|---|---|
| 1 | 2 |
| 3 | 4 |

<!-- image -->
Trailing &amp; text";
        let blocks = parse_blocks(md);
        assert_eq!(
            blocks,
            vec![
                MdBlock::Text("Heading".into()),
                MdBlock::Text("Some line".into()),
                MdBlock::Table(vec![
                    vec!["A".into(), "B".into()],
                    vec!["1".into(), "2".into()],
                    vec!["3".into(), "4".into()],
                ]),
                MdBlock::Text("Trailing & text".into()),
            ]
        );
    }

    #[test]
    fn interior_empty_cells_preserved() {
        let blocks = parse_blocks("| a |  | c |");
        assert_eq!(
            blocks,
            vec![MdBlock::Table(vec![vec!["a".into(), "".into(), "c".into()]])]
        );
    }
}
