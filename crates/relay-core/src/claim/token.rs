//! The claim token as every launcher gives it: an environment variable
//! (FORM-28), which the unikernel's kernel reads from its command line.

use std::ffi::OsString;

/// The variable that holds the claim token.
pub const VAR: &str = "WARDEN_CLAIM_TOKEN";

/// The token in `value`, the variable's value when it is set.
///
/// # Errors
///
/// What is wrong with it, for the launcher.
pub fn read(value: Option<OsString>) -> Result<String, String> {
    let value = value
        .ok_or_else(|| format!("{VAR} is not set: the launcher gives the claim token in it"))?;
    if value.is_empty() {
        return Err(format!("{VAR} is empty"));
    }
    value
        .into_string()
        .ok()
        .filter(|token| b64token(token))
        .ok_or_else(|| format!("{VAR} holds characters a bearer token may not"))
}

/// RFC 6750's `b64token`: one or more of `A-Z a-z 0-9 - . _ ~ + /`, then
/// any number of `=`.
fn b64token(token: &str) -> bool {
    let body = token.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}
