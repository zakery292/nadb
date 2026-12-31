//! Only an authenticated POST asks about releases. The HTTP worker
//! handles the one request. No timer or file survives it.
use std::time::{Duration, Instant};

use crate::fetch::Web;
use crate::upgrade::{newest, Version, RELEASES};

pub fn check() -> (u16, String) {
    let until = Instant::now() + Duration::from_secs(5);
    answer(Web::new().and_then(|web| newest(&web.until(until), RELEASES)))
}

fn answer(result: Result<Version, String>) -> (u16, String) {
    match result {
        // Only the parsed version may enter the URL.
        Ok(v) => (200, format!(r#"{{"ok":true,"version":"{v}","url":"{RELEASES}/tag/v{v}"}}"#)),
        Err(_) => (503, r#"{"ok":false,"error":"offline","detail":"Could not reach github.com. Check this node's internet connection and try again."}"#.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_uses_only_a_version_or_a_plain_error() {
        let (status, r) = answer(Ok(Version::read("1.2.3").unwrap()));
        assert_eq!(status, 200);
        assert_eq!(crate::field(&r, "version"), Some("1.2.3"));
        assert_eq!(crate::field(&r, "url"), Some(format!("{RELEASES}/tag/v1.2.3").as_str()));
        let (status, r) = answer(Err("internal detail".into()));
        assert_eq!(status, 503);
        assert!(r.contains("Could not reach github.com") && !r.contains("internal detail"));
    }
}
