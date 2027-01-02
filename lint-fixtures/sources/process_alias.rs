// std::process::Command, through the module's name.
use std::process;

pub fn case() {
    let _ = process::Command::new("true");
}
