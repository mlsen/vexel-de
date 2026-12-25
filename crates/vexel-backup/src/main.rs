use std::io::{BufRead, IsTerminal};
use std::process::ExitCode;

use vexel_backup::{browse, run, set_up, Config, Outcome, Paths, State, Target};

const USAGE: &str = "\
vexel-backup run [--if-due]   back the home folder up
vexel-backup setup <target>   set the target up: a folder, or [user@]host:path (SSH);
                              reads the password from the standard input
vexel-backup browse           look at the backups in VEXEL Files
vexel-backup status           show target and last backup";

fn main() -> ExitCode {
    vexel_i18n::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some(paths) = Paths::from_env() else {
        eprintln!("vexel-backup: HOME is not set");
        return ExitCode::FAILURE;
    };
    let result = match args.as_slice() {
        ["run"] => run(&paths, false).and_then(|outcome| report(&paths, &outcome)),
        // By the timer: a drive that is not there is nothing to fail for.
        ["run", "--if-due"] => run(&paths, true).map(|_| ()),
        ["setup", target] => Target::parse(target)
            .and_then(|target| Ok((target, read_password()?)))
            .and_then(|(target, password)| set_up(&paths, target, &password)),
        ["browse"] => browse(&paths),
        ["status"] => status(&paths),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("vexel-backup: {err}");
            ExitCode::FAILURE
        }
    }
}

fn read_password() -> Result<String, String> {
    if std::io::stdin().is_terminal() {
        eprintln!("{}", vexel_i18n::t("backup.cli_password"));
    }
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

fn report(paths: &Paths, outcome: &Outcome) -> Result<(), String> {
    match outcome {
        Outcome::Done | Outcome::NotDue => Ok(()),
        Outcome::Off => Err(vexel_i18n::t("backup.err_not_set_up")),
        Outcome::Busy => Err(vexel_i18n::t("backup.err_busy")),
        Outcome::Missing => Err(State::load(paths).error),
    }
}

fn status(paths: &Paths) -> Result<(), String> {
    let config = Config::load(paths)?;
    let state = State::load(paths);
    let target = config.target.map(|t| t.to_string());
    println!("target:       {}", target.as_deref().unwrap_or("-"));
    println!("automatic:    {} ({:?})", config.enabled, config.interval);
    let age = state
        .last_success
        .map(|at| vexel_backup::now().saturating_sub(at) / 60);
    match age {
        Some(minutes) => println!("last backup:  {minutes} min ago"),
        None => println!("last backup:  -"),
    }
    if state.incomplete {
        println!("warning:      {}", vexel_i18n::t("backup.err_incomplete"));
    }
    if !state.error.is_empty() {
        println!("last error:   {}", state.error);
    }
    Ok(())
}
