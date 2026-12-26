//! Cluster description shared by every node and the CLI.
//!
//! `--cluster "0=D@10.0.0.1:7100:7200,1=D@10.0.0.2:7100:7200,2=W@10.0.0.3:7100:7200"`
//! means: id = kind @ host : peer port : client port. Kind D = data, W = witness.
//! Membership is fixed at start-up for now (adding/removing nodes comes later).

use nadb_core::{NodeId, NodeKind};

#[derive(Clone, Debug)]
pub struct Member {
    pub id: NodeId,
    pub kind: NodeKind,
    pub host: String,
    pub peer_port: u16,
    pub client_port: u16,
}

impl Member {
    pub fn peer_addr(&self) -> String {
        format!("{}:{}", self.host, self.peer_port)
    }
    pub fn client_addr(&self) -> String {
        format!("{}:{}", self.host, self.client_port)
    }
}

pub fn parse(spec: &str) -> Result<Vec<Member>, String> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (id, rest) = part.split_once('=').ok_or(format!("'{}': expected id=KIND@host:peer:client", part))?;
        let (kind, addr) = rest.split_once('@').ok_or(format!("'{}': missing @", part))?;
        let id: NodeId = id.parse().map_err(|_| format!("'{}': bad id", part))?;
        let kind = match kind {
            "D" | "d" => NodeKind::Data,
            "W" | "w" => NodeKind::Witness,
            k => return Err(format!("'{}': kind must be D or W, not {}", part, k)),
        };
        let mut bits = addr.rsplitn(3, ':');
        let client_port = bits.next().and_then(|p| p.parse().ok()).ok_or(format!("'{}': bad client port", part))?;
        let peer_port = bits.next().and_then(|p| p.parse().ok()).ok_or(format!("'{}': bad peer port", part))?;
        let host = bits.next().ok_or(format!("'{}': missing host", part))?.to_string();
        out.push(Member { id, kind, host, peer_port, client_port });
    }
    if out.is_empty() {
        return Err("empty cluster".into());
    }
    let mut ids: Vec<NodeId> = out.iter().map(|m| m.id).collect();
    ids.sort();
    ids.dedup();
    if ids.len() != out.len() {
        return Err("duplicate node id".into());
    }
    if !out.iter().any(|m| m.kind == NodeKind::Data) {
        return Err("a cluster needs at least one data node".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses() {
        let m = super::parse("0=D@127.0.0.1:7100:7200, 1=D@h2:7101:7201,2=W@[::1]:7102:7202").unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m[2].host, "[::1]");
        assert_eq!(m[1].client_addr(), "h2:7201");
        assert!(super::parse("0=X@h:1:2").is_err());
        assert!(super::parse("0=W@h:1:2").is_err());
        assert!(super::parse("0=D@h:1:2,0=D@h:3:4").is_err());
    }
}
