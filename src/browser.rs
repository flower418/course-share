//! Open a URL in the user's browser without flashing a console window.

#[cfg(target_os = "linux")]
use crate::config::AppConfig;
use anyhow::{Context, Result};
#[cfg(target_os = "linux")]
use std::env;
#[cfg(target_os = "linux")]
use std::fs;
use std::process::{Command, Stdio};

pub(crate) fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        // A default Firefox often refuses to start when another
        // non-responding instance owns its profile. Prefer Chromium with an
        // isolated profile; fall back to Firefox with its own profile.
        for browser in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ] {
            if command_exists(browser) {
                let profile = AppConfig::data_dir().join("preview-chrome");
                let _ = fs::create_dir_all(&profile);
                let mut command = Command::new(browser);
                command
                    .arg(format!("--user-data-dir={}", profile.display()))
                    .arg("--no-first-run")
                    .arg("--no-default-browser-check")
                    .arg("--new-window")
                    .arg(url);
                return spawn_browser(command);
            }
        }
        if command_exists("firefox") {
            let profile = AppConfig::data_dir().join("preview-firefox");
            let _ = fs::create_dir_all(&profile);
            let mut command = Command::new("firefox");
            command
                .arg("--no-remote")
                .arg("--new-instance")
                .arg("--profile")
                .arg(&profile)
                .arg(url);
            return spawn_browser(command);
        }
        let mut command = Command::new("xdg-open");
        command.arg(url);
        return spawn_browser(command);
    }

    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.arg(url);
        return spawn_browser(command);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        // cmd.exe/`start` and other console hosts flash a terminal window.
        // rundll32 is a GUI process and hands the URL to the default browser
        // through the shell URL handler without creating a console.
        let mut command = Command::new("rundll32.exe");
        command
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW);
        return spawn_browser(command);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let mut command = Command::new("xdg-open");
        command.arg(url);
        spawn_browser(command)
    }
}

fn spawn_browser(mut command: Command) -> Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("打开系统浏览器失败")?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn command_exists(name: &str) -> bool {
    env::var_os("PATH")
        .map(|paths| {
            env::split_paths(&paths).any(|dir| {
                dir.join(name)
                    .metadata()
                    .map(|metadata| metadata.is_file())
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}
