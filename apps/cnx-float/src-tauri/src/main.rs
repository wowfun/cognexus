#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::ffi::OsString;
use std::io;
use std::process::{Command, Stdio};

fn should_detach(args: &[OsString], debug: bool) -> bool {
    !args.iter().any(|arg| arg == "--foreground")
        && (!debug || args.iter().any(|arg| arg == "--background"))
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if should_detach(&args, cfg!(debug_assertions)) {
        // Git Bash waits even for GUI executables. Only the child runs Tauri and
        // owns the single-instance lock. Do not keep the caller's pipes open.
        let mut child = Command::new(env::current_exe()?);
        child
            .arg("--foreground")
            .args(args.iter().filter(|arg| *arg != "--background"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
            };
            child.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            child.process_group(0);
        }
        child.spawn()?;
        return Ok(());
    }

    cnx_float_lib::run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_app_detaches_once_and_debug_builds_stay_attached_by_default() {
        assert!(should_detach(&[], false));
        assert!(!should_detach(&[], true));
        assert!(should_detach(&["--background".into()], true));
        for debug in [true, false] {
            assert!(!should_detach(&["--foreground".into()], debug));
            assert!(!should_detach(
                &["--foreground".into(), "--background".into()],
                debug
            ));
        }
    }
}
