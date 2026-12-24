//! Settings › Contract-note import: the fully resolved command line of the
//! PDF converter / Claude Code fallback, and a **Test** that runs the tool
//! with `--version` (found / version / error) — so a wrong command or PATH
//! shows up in Settings, not halfway through an import.
//!
//! The test spawns exactly what an import would spawn (same command, same
//! Windows `.cmd` fallback for Claude Code), but only with `--version`: no
//! file is read or written, nothing is sent anywhere.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{ai_fix, convert};

/// How long `--version` may take (docling loads its models lazily, but a
/// cold Python start can still take a while).
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TradeTool {
    /// The PDF → Markdown converter (docling or equivalent).
    Converter,
    /// The Claude Code CLI fallback.
    AiFix,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TradeToolCheck {
    /// The command line an import runs, placeholders resolved (example paths).
    pub command_line: String,
    /// Where the command resolves on this computer's PATH (None = not found
    /// there; a direct spawn may still work, e.g. a Windows `.cmd` shim).
    pub resolved_path: Option<String>,
    /// Set by a test run: the command could be started.
    pub found: bool,
    /// First line of `--version` output.
    pub version: Option<String>,
    /// Why the test failed (not found / non-zero exit / timeout), or that the
    /// tool is disabled (empty command).
    pub error: Option<String>,
    /// A test run happened (vs only the command line was described).
    pub tested: bool,
}

/// Describe the command line (and, with `run`, test it).
pub fn check(tool: TradeTool, command: &str, args: &str, run: bool) -> TradeToolCheck {
    let command = command.trim();
    let mut out = TradeToolCheck { command_line: command_line(tool, command, args), ..Default::default() };
    if command.is_empty() {
        out.error = Some(match tool {
            TradeTool::Converter => "No command — PDF import is disabled.".into(),
            TradeTool::AiFix => "No command — the Claude Code fallback is disabled.".into(),
        });
        return out;
    }
    out.resolved_path = which(command).map(|p| p.to_string_lossy().into_owned());
    if !run {
        return out;
    }
    out.tested = true;
    match run_version(tool, command) {
        Ok(v) => {
            out.found = true;
            out.version = v;
        }
        Err(RunError::NotFound(e)) => {
            out.error = Some(format!(
                "'{command}' could not be started: {e}. A GUI app often doesn't see your shell's PATH — use the full path \
                 (`which {command}` / `where {command}` in a terminal)."
            ));
        }
        Err(RunError::Failed(e)) => {
            out.found = true;
            out.error = Some(e);
        }
    }
    out
}

/// The command line an import runs, shell-style quoted for display.
pub fn command_line(tool: TradeTool, command: &str, args: &str) -> String {
    let command = command.trim();
    if command.is_empty() {
        return String::new();
    }
    let rest: Vec<String> = match tool {
        TradeTool::Converter => {
            let (input, dir) = convert::staged_input("<file>");
            convert::build_args(args, &input, &dir)
        }
        TradeTool::AiFix => ai_fix::CLI_ARGS.iter().map(|s| s.to_string()).collect(),
    };
    let mut line = std::iter::once(command.to_string()).chain(rest).map(|t| quote(&t)).collect::<Vec<_>>().join(" ");
    if tool == TradeTool::AiFix {
        line.push_str("   (prompt on stdin, run in an isolated temp folder)");
    }
    line
}

fn quote(t: &str) -> String {
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        format!("\"{t}\"")
    } else {
        t.to_string()
    }
}

/// Resolve `command` the way the OS would: a path is checked as is, a bare
/// name is searched on PATH (with PATHEXT on Windows).
pub fn which(command: &str) -> Option<PathBuf> {
    let p = Path::new(command);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let exts: Vec<String> = if cfg!(windows) {
        let mut v = vec![String::new()];
        if p.extension().is_none() {
            let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
            v.extend(pathext.split(';').filter(|e| !e.is_empty()).map(|e| e.to_ascii_lowercase()));
        }
        v
    } else {
        vec![String::new()]
    };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        exts.iter().map(|e| dir.join(format!("{command}{e}"))).find(|c| is_executable(c))
    })
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

enum RunError {
    NotFound(std::io::Error),
    Failed(String),
}

fn run_version(tool: TradeTool, command: &str) -> Result<Option<String>, RunError> {
    let spawn = |cmd: &str| {
        Command::new(cmd)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    let mut child = match spawn(command) {
        Ok(c) => c,
        // Same fallback as the import: an npm-installed CLI is a `.cmd` shim.
        Err(e)
            if tool == TradeTool::AiFix
                && cfg!(windows)
                && e.kind() == std::io::ErrorKind::NotFound
                && Path::new(command).extension().is_none() =>
        {
            spawn(&format!("{command}.cmd")).map_err(RunError::NotFound)?
        }
        Err(e) => return Err(RunError::NotFound(e)),
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_end(&mut s);
        }
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_end(&mut s);
        }
        s
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Failed(format!("'{command} --version' gave no answer in {} s.", TIMEOUT.as_secs())));
            }
            Err(e) => return Err(RunError::Failed(format!("could not wait for '{command}': {e}"))),
        }
    };
    let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
    let first = |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.chars().take(200).collect::<String>());
    if !status.success() {
        let why = first(&stderr).or_else(|| first(&stdout)).unwrap_or_else(|| "no output".into());
        return Err(RunError::Failed(format!("'{command} --version' failed ({status}): {why}")));
    }
    Ok(first(&stdout).or_else(|| first(&stderr)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converter_line_resolves_placeholders_and_quotes_spaces() {
        let line = command_line(TradeTool::Converter, "/opt/My Tools/docling", "{input} --output {output}");
        let (input, dir) = convert::staged_input("<file>");
        assert!(line.starts_with("\"/opt/My Tools/docling\" "), "{line}");
        assert!(line.contains(&*input.to_string_lossy()), "{line}");
        assert!(line.ends_with(&format!("--output {}", quote(&dir.to_string_lossy()))), "{line}");
        // An empty template still passes the input.
        let bare = command_line(TradeTool::Converter, "docling", "  ");
        assert_eq!(bare, format!("docling {}", quote(&input.to_string_lossy())));
    }

    #[test]
    fn ai_fix_line_shows_the_fixed_read_only_flags() {
        let line = command_line(TradeTool::AiFix, "claude", "");
        assert!(line.starts_with("claude -p --output-format json --allowedTools Read,Glob,Grep --disallowedTools "), "{line}");
        assert!(line.contains("stdin"));
    }

    #[test]
    fn empty_command_is_reported_disabled_without_running() {
        let c = check(TradeTool::Converter, "  ", "{input}", true);
        assert!(!c.tested && !c.found && c.command_line.is_empty());
        assert!(c.error.unwrap().contains("disabled"));
    }

    #[test]
    fn a_missing_command_is_not_found() {
        let c = check(TradeTool::AiFix, "tally-bridge-no-such-tool-xyz", "", true);
        assert!(c.tested && !c.found && c.resolved_path.is_none());
        assert!(c.error.unwrap().contains("could not be started"));
    }

    #[cfg(unix)]
    #[test]
    fn a_working_tool_reports_its_version_and_path() {
        let dir = std::env::temp_dir().join(format!("tb-toolcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("fake-docling");
        std::fs::write(&ok, "#!/bin/sh\necho 'Docling version: 9.9.9'\n").unwrap();
        let bad = dir.join("broken-tool");
        std::fs::write(&bad, "#!/bin/sh\necho 'ModuleNotFoundError: torch' >&2\nexit 3\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        for p in [&ok, &bad] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let c = check(TradeTool::Converter, &ok.to_string_lossy(), "{input}", true);
        assert_eq!((c.found, c.version.as_deref(), c.error.as_deref()), (true, Some("Docling version: 9.9.9"), None));
        assert_eq!(c.resolved_path.as_deref(), Some(&*ok.to_string_lossy()));
        let c = check(TradeTool::Converter, &bad.to_string_lossy(), "{input}", true);
        assert!(c.found && c.version.is_none());
        assert!(c.error.as_deref().unwrap().contains("torch"), "{:?}", c.error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn which_finds_a_bare_name_on_path() {
        if cfg!(unix) {
            assert!(which("sh").is_some());
        }
        assert!(which("tally-bridge-no-such-tool-xyz").is_none());
    }
}
