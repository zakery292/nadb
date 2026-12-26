//! Log payload format for key/value changes, applied to the storage engine
//! (nadb-store) at the entry's log index.

use crate::codec::{Dec, Enc};

pub enum Op {
    Put(String, String),
    Del(String),
}

pub fn encode(op: &Op) -> Vec<u8> {
    let mut e = Enc::new();
    match op {
        Op::Put(k, v) => {
            e.u8(1).bytes(k.as_bytes()).bytes(v.as_bytes());
        }
        Op::Del(k) => {
            e.u8(2).bytes(k.as_bytes());
        }
    }
    e.0
}

/// (key, Some(value)) for a put, (key, None) for a delete; None for an empty
/// (no-op) or unreadable payload.
pub fn decode(payload: &[u8]) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    if payload.is_empty() {
        return None;
    }
    let mut d = Dec::new(payload);
    let r = (|| -> std::io::Result<(Vec<u8>, Option<Vec<u8>>)> {
        match d.u8()? {
            1 => Ok((d.bytes()?, Some(d.bytes()?))),
            2 => Ok((d.bytes()?, None)),
            t => Err(std::io::Error::other(format!("unknown op {}", t))),
        }
    })();
    match r {
        Ok(x) => Some(x),
        Err(e) => {
            eprintln!("nadb: skipping unreadable log payload: {}", e);
            None
        }
    }
}
