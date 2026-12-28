//! Runs `ai_knowledge serve` in the background, as a launchd agent or a systemd user service.
use std::{
    io,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

use ai_knowledge::{EngineError, Result};

const NAME: &str = "ai_knowledge";
const MACOS: bool = cfg!(target_os = "macos");

#[derive(Debug, Clone, Copy)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Logs { follow: bool },
}

pub fn run(action: Action) -> Result<()> {
    match action {
        Action::Start => {
            start()?;
            start_at_login(true)
        }
        Action::Stop => {
            stop()?;
            start_at_login(false)
        }
        // Does not change whether it starts at login.
        Action::Restart => {
            stop()?;
            start()
        }
        Action::Logs { follow } => logs(follow),
    }
}

fn start() -> Result<()> {
    if is_running()? {
        println!("Already running");
        return Ok(());
    }
    if MACOS {
        let plist = installed_plist()?;
        // A server that stopped after an error is still loaded.
        stop()?;
        check(
            Command::new("launchctl")
                .args(["bootstrap", &domain()?])
                .arg(plist),
        )?;
    } else {
        check(Command::new("systemctl").args(["--user", "start", NAME]))?;
    }
    // A server that cannot start, such as with a port that is in use, exits within this time.
    sleep(Duration::from_secs(1));
    if !is_running()? {
        return Err(failed("the server did not start, see `ai_knowledge logs`"));
    }
    println!("Started");
    Ok(())
}

fn stop() -> Result<()> {
    if !MACOS {
        return check(Command::new("systemctl").args(["--user", "stop", NAME]));
    }
    if job()?.is_none() {
        return Ok(());
    }
    // It can report an error while the server is still stopping, so only the result counts.
    output(Command::new("launchctl").args(["bootout", &target()?]))?;
    // launchd kills a server that does not stop within 20 seconds.
    for _ in 0..500 {
        if job()?.is_none() {
            println!("Stopped");
            return Ok(());
        }
        sleep(Duration::from_millis(50));
    }
    Err(failed("launchd could not stop the server"))
}

/// Does not start or stop the server now.
fn start_at_login(on: bool) -> Result<()> {
    if !MACOS {
        let verb = if on { "enable" } else { "disable" };
        return check(Command::new("systemctl").args(["--user", "--quiet", verb, NAME]));
    }
    let folder = home()?.join("Library/LaunchAgents");
    let link = folder.join(format!("{NAME}.plist"));
    match std::fs::remove_file(&link) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    if on {
        std::fs::create_dir_all(&folder)?;
        // Not a copy, so that the next `make install` also changes what starts at login.
        std::os::unix::fs::symlink(installed_plist()?, link)?;
    }
    Ok(())
}

fn is_running() -> Result<bool> {
    if MACOS {
        return Ok(job()?.is_some_and(|job| job.contains("\n\tpid = ")));
    }
    let status = Command::new("systemctl")
        .args(["--user", "--quiet", "is-active", NAME])
        .status()?;
    Ok(status.success())
}

fn logs(follow: bool) -> Result<()> {
    let mut command = if MACOS {
        let log = home()?.join(format!("Library/Logs/{NAME}.log"));
        if !log.exists() {
            println!("No messages yet");
            return Ok(());
        }
        let mut command = Command::new("tail");
        command.args(["-n", "100"]);
        if follow {
            command.arg("-f");
        }
        command.arg(log);
        command
    } else {
        let mut command = Command::new("journalctl");
        command.args(["--user", "-u", NAME, "-n", "100"]);
        if follow {
            command.arg("-f");
        }
        command
    };
    Err(command.exec().into())
}

/// What launchd knows about the service. `None` if it is not loaded.
fn job() -> Result<Option<String>> {
    let out = output(Command::new("launchctl").args(["print", &target()?]))?;
    Ok(out
        .status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// The user's graphical login. Named in full, so that it is also found from SSH.
fn domain() -> Result<String> {
    let out = output(Command::new("id").arg("-u"))?;
    Ok(format!(
        "gui/{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

fn target() -> Result<String> {
    Ok(format!("{}/{NAME}", domain()?))
}

/// launchd starts everything in ~/Library/LaunchAgents at login, so the file is in another folder
/// until the user asks for that.
fn installed_plist() -> Result<PathBuf> {
    let path = home()?.join(format!("Library/Application Support/{NAME}/{NAME}.plist"));
    if !path.exists() {
        return Err(failed(
            "the service is not installed, run `make install` in the folder of ai_knowledge",
        ));
    }
    Ok(path)
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| failed("HOME is not set"))
}

fn output(command: &mut Command) -> Result<std::process::Output> {
    Ok(command.stdin(Stdio::null()).output()?)
}

fn check(command: &mut Command) -> Result<()> {
    if command.status()?.success() {
        return Ok(());
    }
    Err(failed(&format!(
        "{} failed",
        command.get_program().to_string_lossy()
    )))
}

fn failed(message: &str) -> EngineError {
    io::Error::other(message).into()
}
