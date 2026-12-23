//! Shell out to a user-configured PDF→Markdown converter (docling or any
//! equivalent) to turn a contract-note PDF into Markdown the `contract_md`
//! parser understands.
//!
//! The converter is external and heavyweight (a Python tool), so it is never
//! bundled — the user configures it in Settings as two separate fields: a
//! **command** (the executable, taken as-is — never split, so a full path
//! containing spaces works) and an **arguments** template (whitespace-split,
//! with `{input}`/`{output}` substituted). The command is run directly, not
//! through a shell, so no shell quoting/escaping is involved.
//!
//! Output recovery mirrors docling's own default behavior (`docling <pdf>`
//! writes `<pdf-with-.md-extension>` next to the input, no flags needed): the
//! child process runs with its working directory set to the input's own
//! directory, and after it exits the app looks for a file at the input's path
//! with the extension changed to `.md`. `{output}` in the arguments template
//! resolves to that same **directory** (docling's own `--output` flag takes a
//! directory, not a file — handing it a file-shaped path makes docling create
//! that as a directory and write the real file *inside* it, doubling the
//! path). Since the directory is the input's own, `{output}` is normally
//! unnecessary: plain `{input}` already resolves to the same place. If no
//! file appears there, the command's stdout is read instead (for converters
//! that print Markdown rather than writing a file).

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Settings keys holding the converter command and its arguments template.
pub const CONVERTER_COMMAND_KEY: &str = "trades.pdfConverterCommand";
pub const CONVERTER_ARGS_KEY: &str = "trades.pdfConverterArgs";

/// Default converter used out of the box when nothing has been configured yet
/// (`docling {input} --output {output}`). `{output}` resolves to the input's
/// own directory, which is where docling's `--output` flag writes the `.md`.
/// Kept in sync with the Settings UI prefill (`SettingsView.tsx`).
pub const DEFAULT_CONVERTER_COMMAND: &str = "docling";
pub const DEFAULT_CONVERTER_ARGS: &str = "{input} --output {output}";

/// Convert `pdf_bytes` to Markdown by running `command` with `args_template`.
/// `tag` makes the temp file names unique (the file hash). Errors carry
/// actionable text so the UI can tell the user to fix their Settings command.
///
/// The blocking file/process work runs on a blocking thread (`spawn_blocking`)
/// via `std::process::Command`, so it neither stalls the async executor nor
/// depends on the tokio IO/process reactor being enabled in the host runtime.
pub async fn pdf_to_markdown(
    command: &str,
    args_template: &str,
    pdf_bytes: &[u8],
    tag: &str,
) -> Result<String> {
    let command = command.trim().to_string();
    if command.is_empty() {
        return Err(Error::InvalidInput(
            "no PDF converter is configured — set a docling (or equivalent) command in Settings \
             before importing PDF contract notes"
                .into(),
        ));
    }
    let args_template = args_template.trim().to_string();
    let bytes = pdf_bytes.to_vec();
    let safe: String = tag.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();

    tokio::task::spawn_blocking(move || run_blocking(&command, &args_template, &bytes, &safe))
        .await
        .map_err(|e| Error::InvalidInput(format!("PDF conversion task failed: {e}")))?
}

fn run_blocking(command: &str, args_template: &str, pdf_bytes: &[u8], safe: &str) -> Result<String> {
    let (input, dir) = staged_input(safe);
    // Matches docling's own default: same location, extension changed to .md.
    let expected_output = input.with_extension("md");

    std::fs::write(&input, pdf_bytes)
        .map_err(|e| Error::InvalidInput(format!("could not stage the PDF for conversion: {e}")))?;

    let result = run_converter(command, args_template, &input, &expected_output, &dir);
    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&expected_output);
    result
}

/// The arguments the converter is run with: `{input}` = the staged PDF,
/// `{output}` = its directory (docling's `--output` takes a directory). An
/// empty template still passes the input path. Arguments split on
/// whitespace — no shell. Shared with Settings' resolved command line.
pub fn build_args(args_template: &str, input: &Path, work_dir: &Path) -> Vec<String> {
    let args_template = args_template.trim();
    if args_template.is_empty() {
        return vec![input.to_string_lossy().into_owned()];
    }
    args_template
        .split_whitespace()
        .map(|t| t.replace("{input}", &input.to_string_lossy()).replace("{output}", &work_dir.to_string_lossy()))
        .collect()
}

/// Where an import stages the PDF (`{input}`) for file `tag`, and the
/// directory `{output}` resolves to.
pub fn staged_input(tag: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir();
    (dir.join(format!("tally-trade-{}-{}.pdf", std::process::id(), tag)), dir)
}

fn run_converter(
    command: &str,
    args_template: &str,
    input: &Path,
    expected_output: &Path,
    work_dir: &Path,
) -> Result<String> {
    // An empty template still needs the input path passed through. `{output}`
    // is the *directory* to write into (docling's `--output` flag semantics),
    // not the expected file — that directory is always the input's own, the
    // same place `expected_output` is read back from below.
    let args = build_args(args_template, input, work_dir);

    // Run with cwd = the input's own directory. docling's default output
    // location is relative to where it runs, so this makes "writes next to
    // the input" true regardless of whether that default is spelled as
    // "cwd" or "the input's directory" internally.
    let out = std::process::Command::new(command).args(&args).current_dir(work_dir).output().map_err(|e| {
        Error::InvalidInput(format!(
            "could not run the PDF converter '{command}': {e}. If this command works in a \
             terminal but not here, a GUI app often doesn't see your shell's PATH — try the full \
             path to the executable (run `which {command}` in a terminal to find it)."
        ))
    })?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        return Err(Error::InvalidInput(format!(
            "the PDF converter failed ({}): {tail}",
            out.status
        )));
    }

    // Prefer the file the converter wrote (docling's default); fall back to
    // stdout for converters that print Markdown directly instead. Read as
    // bytes and decode lossily — real-world docling output has been seen
    // carrying a stray non-UTF-8 byte (e.g. a Windows-1252 en-dash), which
    // must not hard-fail the whole import.
    if let Ok(bytes) = std::fs::read(expected_output) {
        let md = String::from_utf8_lossy(&bytes).into_owned();
        if !md.trim().is_empty() {
            return Ok(md);
        }
    }
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !stdout.trim().is_empty() {
        return Ok(stdout);
    }
    Err(Error::InvalidInput(format!(
        "the PDF converter produced no output — expected a file at {} or non-empty output on \
         stdout. Check the command/arguments in Settings.",
        expected_output.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_command_is_a_clear_error() {
        let err = pdf_to_markdown("  ", "{input}", b"%PDF", "abc").await.unwrap_err().to_string();
        assert!(err.contains("no PDF converter"), "{err}");
    }

    #[tokio::test]
    async fn stdout_fallback_when_no_file_is_written() {
        // `cat {input}` prints the bytes; nothing is written to the expected
        // <input>.md path, so stdout is used.
        let md = pdf_to_markdown("cat", "{input}", b"# hello contract note", "t1").await.unwrap();
        assert!(md.contains("hello contract note"));
    }

    #[tokio::test]
    async fn output_placeholder_is_a_directory_not_a_file() {
        // `{output}` must resolve to the input's own directory (docling's
        // `--output` flag takes a directory, not a file — handing it a
        // file-shaped path makes docling create *that* as a directory and
        // write the real file inside it, doubling the path).
        let printed = pdf_to_markdown("echo", "{output}", b"unused", "t2").await.unwrap();
        let printed = printed.trim();
        assert!(!printed.ends_with(".md"), "{printed}");
        assert_eq!(std::path::PathBuf::from(printed), std::env::temp_dir());
    }

    #[tokio::test]
    async fn reads_the_file_the_converter_wrote_into_the_output_directory() {
        // Mimic docling's real shape: given `{output}` (a directory), the
        // tool writes `<input-stem>.md` inside it. `run_converter` is
        // exercised directly (rather than via a shell) so the target
        // filename can be computed exactly as the app itself computes it.
        let dir = std::env::temp_dir();
        let input = dir.join("tally-trade-test-output-dir.pdf");
        let expected_output = input.with_extension("md");
        std::fs::write(&input, b"unused").unwrap();
        let _ = std::fs::remove_file(&expected_output);

        // `cp {input} {output}/<stem>.md` — the filename half is fixed here
        // (not derived from `{output}`) since our substitution has no
        // string-manipulation ability; the directory half still proves
        // `{output}` names the right place.
        let target_name = expected_output.file_name().unwrap().to_string_lossy().into_owned();
        let args = format!("{{input}} {{output}}/{target_name}");
        let md = run_converter("cp", &args, &input, &expected_output, &dir).unwrap();
        assert_eq!(md, "unused");

        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&expected_output);
    }

    #[tokio::test]
    async fn a_failing_command_surfaces_its_error() {
        let err = pdf_to_markdown("false", "{input}", b"x", "t3").await.unwrap_err().to_string();
        assert!(err.contains("converter failed"), "{err}");
    }

    #[tokio::test]
    async fn empty_args_template_still_passes_the_input_path() {
        // Mirrors the plain `docling {input}` usage with args left blank.
        let md = pdf_to_markdown("cat", "", b"body only", "t4").await.unwrap();
        assert_eq!(md, "body only");
    }

    #[tokio::test]
    async fn a_command_not_found_names_the_path_hint() {
        let err = pdf_to_markdown("definitely-not-a-real-binary", "{input}", b"x", "t5")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("shell's PATH"), "{err}");
    }
}
