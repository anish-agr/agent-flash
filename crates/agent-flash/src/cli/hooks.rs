//! `flash hooks`: Agent Flash's entries in the settings of Claude Code, Gemini CLI, Codex
//! and Antigravity.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use flash_core::settings::{self, Change, Host, Install, RemoteAgent};
use serde_json::Value;

use super::{Env, Outcome, style};
use crate::{paths, store};

#[derive(Subcommand)]
pub enum HooksAction {
    /// Add Agent Flash's hooks, replacing any older ones
    Install {
        /// A settings file other than ~/.claude/settings.json
        #[arg(long)]
        settings: Option<PathBuf>,
        /// Print the result instead of writing it
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove Agent Flash's hooks and nothing else
    Uninstall {
        #[arg(long)]
        settings: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show whether the hooks are installed and current
    Status {
        #[arg(long)]
        settings: Option<PathBuf>,
    },
    /// Print hooks for another machine, such as WSL, that point at this agent
    Remote {
        /// This machine, as the other one reaches it: an address or a host name
        host: String,
    },
    /// Add Agent Flash's hooks to Gemini CLI, so Gemini sessions flash as well
    Gemini {
        /// A settings file other than ~/.gemini/settings.json
        #[arg(long)]
        settings: Option<PathBuf>,
        /// Print the result instead of writing it
        #[arg(long)]
        dry_run: bool,
    },
    /// Add Agent Flash's hooks to Antigravity, so its sessions flash as well
    Antigravity {
        /// A hooks file other than ~/.gemini/config/hooks.json
        #[arg(long)]
        file: Option<PathBuf>,
        /// Print the result instead of writing it
        #[arg(long)]
        dry_run: bool,
    },
    /// Add Agent Flash's hooks to Codex, so Codex sessions flash as well
    Codex {
        /// A hooks file other than ~/.codex/hooks.json
        #[arg(long)]
        file: Option<PathBuf>,
        /// Print the result instead of writing it
        #[arg(long)]
        dry_run: bool,
    },
}

pub fn run(env: &Env, action: HooksAction) -> Outcome {
    match action {
        HooksAction::Install { settings, dry_run } => {
            add(env, settings.unwrap_or_else(paths::claude_settings), Host::ClaudeCode, dry_run)?;
        }
        HooksAction::Uninstall { settings, dry_run } => {
            let path = settings.unwrap_or_else(paths::claude_settings);
            match uninstall(&path, dry_run)? {
                Some(change) => describe(&path, &change, dry_run),
                None => println!("{} does not exist; nothing to remove", paths::display(&path)),
            }
        }
        HooksAction::Status { settings } => {
            let path = settings.unwrap_or_else(paths::claude_settings);
            println!("{}  {}", paths::display(&path), inspect(&path, env.port(), Host::default()));
        }
        HooksAction::Remote { host } => remote(env, &host)?,
        HooksAction::Gemini { settings, dry_run } => {
            add(env, settings.unwrap_or_else(paths::gemini_settings), Host::Gemini, dry_run)?;
        }
        HooksAction::Antigravity { file, dry_run } => {
            add(env, file.unwrap_or_else(paths::antigravity_hooks), Host::Antigravity, dry_run)?;
        }
        HooksAction::Codex { file, dry_run } => {
            if add(env, file.unwrap_or_else(paths::codex_hooks), Host::Codex, dry_run)? {
                println!("{}", style::dim("Codex will not run a new hook until you have reviewed it there."));
            }
        }
    }
    Ok(())
}

/// Adds the hooks for `host` to `path` and says so. Returns whether the file changed.
fn add(env: &Env, path: PathBuf, host: Host, dry_run: bool) -> Result<bool, String> {
    let program = std::env::current_exe().map_err(|e| format!("cannot locate this executable: {e}"))?;
    let change = install(env, &path, &program, host, dry_run)?;
    describe(&path, &change, dry_run);
    Ok(change.changed && !dry_run)
}

/// Prints a `settings.json` for Claude Code on another machine, with hooks that
/// reach this agent and carry its token. Agent Flash itself is not needed there.
fn remote(env: &Env, host: &str) -> Outcome {
    let token = store::read_token(&env.paths.token_file())
        .ok_or("there is no token yet; start the agent once with `flash agent start`")?;
    let url = format!("http://{host}:{}", env.port());
    let spec = Install {
        port: env.port(),
        program: String::new(),
        remote: Some(RemoteAgent { url, token }),
        host: Host::default(),
    };
    let change = settings::install(None, &spec).map_err(|e| e.to_string())?;
    // The settings go to stdout so they can be redirected to a file; everything the
    // reader has to do about it goes to stderr.
    println!("{}", change.text);
    if !env.config.agent.remote {
        eprintln!(
            "{} this agent still listens on loopback only. Run `flash config set agent.remote true` and restart it,",
            style::yellow("note:")
        );
        eprintln!("      or the other machine cannot reach it.");
    }
    eprintln!("Merge the hooks above into ~/.claude/settings.json on the other machine.");
    eprintln!("They carry this agent's token, so treat that file as a secret.");
    Ok(())
}

/// Installs the hooks in `path`, keeping a copy of the previous file.
pub fn install(env: &Env, path: &Path, program: &Path, host: Host, dry_run: bool) -> Result<Change, String> {
    let original = read(path)?;
    let spec = Install { port: env.port(), program: program.display().to_string(), remote: None, host };
    let change = settings::install(original.as_deref(), &spec).map_err(|e| e.to_string())?;
    if !dry_run {
        remember(env, path);
        if change.changed {
            write(path, original.as_deref(), &change.text)?;
        }
    }
    Ok(change)
}

/// Brings the hooks in Gemini CLI, Codex and Antigravity up to date with this version. A tool that
/// has none of ours is left alone.
pub fn refresh_others(env: &Env, program: &Path) -> Vec<(PathBuf, Result<Change, String>)> {
    let others = [
        (paths::gemini_settings(), Host::Gemini),
        (paths::codex_hooks(), Host::Codex),
        (paths::antigravity_hooks(), Host::Antigravity),
    ];
    others
        .into_iter()
        .filter(|(path, _)| matches!(uninstall(path, true), Ok(Some(change)) if change.removed > 0))
        .map(|(path, host)| {
            let result = install(env, &path, program, host, false);
            (path, result)
        })
        .collect()
}

/// The files hooks were ever written to, one path a line. `CLAUDE_CONFIG_DIR` and
/// `--settings` can put them anywhere, and uninstalling has to find them all again.
fn record(env: &Env) -> PathBuf {
    env.paths.data_dir.join("hook-files")
}

fn remember(env: &Env, path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned()).display().to_string();
    let known = fs::read_to_string(record(env)).unwrap_or_default();
    if !known.lines().any(|line| line == path) {
        let _ = store::write_atomic(&record(env), format!("{known}{path}\n").as_bytes());
    }
}

/// Removes the hooks from every file known to hold them: the ones written to before,
/// and where each tool keeps its settings.
pub fn uninstall_everywhere(env: &Env) -> Vec<(PathBuf, Result<usize, String>)> {
    let mut files = vec![
        paths::claude_settings(),
        paths::home().join(".claude").join("settings.json"),
        paths::gemini_settings(),
        paths::codex_hooks(),
        paths::antigravity_hooks(),
    ];
    files.extend(fs::read_to_string(record(env)).unwrap_or_default().lines().map(PathBuf::from));
    let results = uninstall_from(files);
    if results.iter().all(|(_, result)| result.is_ok()) {
        let _ = fs::remove_file(record(env));
    }
    results
}

/// One file that cannot be read or written does not keep the hooks in the others.
fn uninstall_from(files: Vec<PathBuf>) -> Vec<(PathBuf, Result<usize, String>)> {
    let mut results: Vec<(PathBuf, Result<usize, String>)> = Vec::new();
    for path in files {
        if results.iter().all(|(done, _)| *done != path) {
            let removed = uninstall(&path, false)
                .map(|change| change.map_or(0, |c| c.removed))
                .map_err(|e| format!("could not remove the hooks from {}: {e}", paths::display(&path)));
            results.push((path, removed));
        }
    }
    results
}

pub fn uninstall(path: &Path, dry_run: bool) -> Result<Option<Change>, String> {
    let Some(original) = read(path)? else { return Ok(None) };
    let change = settings::uninstall(&original).map_err(|e| e.to_string())?;
    if change.changed && !dry_run {
        write(path, Some(&original), &change.text)?;
    }
    Ok(Some(change))
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

fn write(path: &Path, original: Option<&str>, text: &str) -> Result<(), String> {
    if let Some(original) = original {
        let name = path.file_name().map_or_else(|| "settings.json".into(), |n| n.to_string_lossy().into_owned());
        let backup = path.with_file_name(format!("{name}.agent-flash-backup"));
        store::write_atomic(&backup, original.as_bytes())
            .map_err(|e| format!("could not back up {}: {e}", path.display()))?;
    }
    store::write_atomic(path, text.as_bytes()).map_err(|e| format!("could not write {}: {e}", path.display()))
}

fn describe(path: &Path, change: &Change, dry_run: bool) {
    let shown = paths::display(path);
    if !change.changed {
        println!("{shown} is already up to date");
        return;
    }
    if dry_run {
        print!("{}", change.text);
        println!("{}", style::dim(&format!("(dry run: {shown} was not changed)")));
        return;
    }
    if change.added > 0 {
        let replaced =
            if change.removed > 0 { format!(", replacing {} older ones", change.removed) } else { String::new() };
        println!("added {} hooks to {shown}{replaced}", change.added);
        println!("{}", style::dim("Sessions read their hooks when they start; restart the open ones to use these."));
    } else {
        println!("removed {} hooks from {shown}", change.removed);
    }
}

/// The `flash` executable that the installed SessionStart hook runs.
pub fn installed_program(settings_text: &str) -> Option<String> {
    let root: Value = serde_json::from_str(settings_text.trim_start_matches('\u{feff}')).ok()?;
    root.get("hooks")?
        .get("SessionStart")?
        .as_array()?
        .iter()
        .filter_map(|group| group.get("hooks")?.as_array())
        .flatten()
        .find(|hook| hook.get("args").is_some() && settings::is_flash_hook(hook))
        .and_then(|hook| Some(hook.get("command")?.as_str()?.to_owned()))
}

/// One line on the state of the hooks in `path`.
pub fn inspect(path: &Path, port: u16, host: Host) -> String {
    let text = match read(path) {
        Ok(Some(text)) => text,
        Ok(None) => return style::yellow("not installed · run `flash hooks install`"),
        Err(e) => return style::red(&e),
    };
    let program = installed_program(&text);
    let spec = Install { port, program: program.clone().unwrap_or_default(), remote: None, host };
    match settings::inspect(&text, &spec) {
        Err(e) => style::red(&e.to_string()),
        Ok(_) if settings::hooks_disabled(&text) => style::red("installed, but disableAllHooks turns every hook off"),
        Ok(report) if report.current == 0 && report.outdated == 0 => {
            style::yellow("not installed · run `flash hooks install`")
        }
        Ok(report) if report.up_to_date() => match program {
            Some(program) if !Path::new(&program).is_file() => {
                style::red(&format!("installed, but {program} is missing · run `flash hooks install`"))
            }
            _ => style::green("installed"),
        },
        Ok(_) => style::yellow("out of date · run `flash hooks install`"),
    }
}

pub fn summary(env: &Env) -> String {
    inspect(&paths::claude_settings(), env.port(), Host::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_program_the_session_start_hook_runs() {
        let spec =
            Install { port: 47_823, program: "/opt/flash/bin/flash".into(), remote: None, host: Host::default() };
        let text = settings::install(None, &spec).unwrap().text;
        assert_eq!(installed_program(&text).as_deref(), Some("/opt/flash/bin/flash"));
        assert_eq!(installed_program("{}"), None);
    }

    #[test]
    fn a_broken_file_does_not_keep_the_hooks_in_the_others() {
        let dir = std::env::temp_dir().join(format!("agent-flash-hooks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let spec = Install { port: 1, program: "/bin/flash".into(), remote: None, host: Host::Codex };
        let (broken, good) = (dir.join("broken.json"), dir.join("good.json"));
        fs::write(&broken, "{ not json").unwrap();
        fs::write(&good, settings::install(None, &spec).unwrap().text).unwrap();
        let results = uninstall_from(vec![broken, good.clone(), good.clone(), dir.join("missing.json")]);
        assert!(results[0].1.is_err());
        assert_eq!(results[1].1, Ok(settings::CODEX_SUBSCRIPTIONS.len()));
        assert_eq!(results[2].1, Ok(0), "a missing file is not a failure, and good.json was done once");
        assert_eq!(results.len(), 3);
        assert!(!fs::read_to_string(&good).unwrap().contains("flash"));
        let _ = fs::remove_dir_all(&dir);
    }
}
