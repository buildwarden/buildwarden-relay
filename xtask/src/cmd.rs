//! Running the tools the checks are made of: cargo, rustup, git, go and curl.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use crate::Result;

/// A command to run in a directory, shown as it would be typed.
pub struct Cmd {
    command: Command,
    shown: String,
}

impl Cmd {
    pub fn new(program: &str, dir: &Path) -> Self {
        let mut command = Command::new(program);
        command.current_dir(dir);
        Cmd {
            command,
            shown: program.to_string(),
        }
    }

    /// `cargo` on the host toolchain: the one rust-toolchain.toml names.
    pub fn cargo(dir: &Path) -> Self {
        Cmd::new("cargo", dir)
    }

    /// `cargo` on the given channel, through `rustup run`.
    pub fn cargo_on(channel: &str, dir: &Path) -> Self {
        Cmd::new("rustup", dir).args(["run", channel, "cargo"])
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for arg in args {
            let arg = arg.as_ref();
            self.shown.push(' ');
            self.shown.push_str(&arg.to_string_lossy());
            self.command.arg(arg);
        }
        self
    }

    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.command.env(key, value);
        self
    }

    /// Removes from its environment every variable whose name `drop` picks.
    pub fn without_env(mut self, drop: impl Fn(&str) -> bool) -> Self {
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(&drop) {
                self.command.env_remove(key);
            }
        }
        self
    }

    /// Runs it with the terminal's output, and fails unless it exits 0.
    pub fn run(mut self) -> Result {
        let status = self
            .command
            .status()
            .map_err(|e| format!("cannot run `{}`: {e}", self.shown))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("`{}` failed ({status})", self.shown))
        }
    }

    /// Runs it and returns what it printed, whether or not it exited 0.
    pub fn output(mut self) -> Result<Output> {
        self.command
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run `{}`: {e}", self.shown))
    }

    /// Runs it and returns its standard output; fails unless it exits 0.
    pub fn read(self) -> Result<String> {
        let shown = self.shown.clone();
        let output = self.output()?;
        if !output.status.success() {
            return Err(format!(
                "`{shown}` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn shown(&self) -> &str {
        &self.shown
    }
}
