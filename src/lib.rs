//! rpm-ostree — ostree deployment model + backend dispatch.
//!
//! Parses `rpm-ostree status` output: state line, deployment triples
//! (`<ref-spec> <checksum> <location>`), package layering, and
//! rollback/pending markers.
#![forbid(unsafe_code)]
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

/// Locate a backend binary on PATH or in sbin dirs.
pub fn find_backend(name: &str) -> Option<String> {
    let mut cands = vec![name.to_string()];
    for d in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        cands.push(format!("{d}/{name}"));
    }
    cands.into_iter().find(|c| PathBuf::from(c).exists())
}

/// Run backend with args.
pub fn run_backend(name: &str, args: &[OsString]) -> std::io::Result<Option<ExitStatus>> {
    match find_backend(name) {
        Some(b) => Ok(Some(Command::new(b).args(args).status()?)),
        None => Ok(None),
    }
}

// ---------- rpm-ostree status model ----------

/// Daemon state from the `State:` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonState {
    #[default]
    Unknown,
    Idle,
    Busy,
    Updating,
}

impl DaemonState {
    fn parse(s: &str) -> Self {
        match s.trim() {
            "idle" => DaemonState::Idle,
            "busy" => DaemonState::Busy,
            "updating" | "pulling" | "deploying" => DaemonState::Updating,
            _ => DaemonState::Unknown,
        }
    }
}

/// One ostree deployment (a bootable tree slot).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// Commit checksum (hex, usually 64 chars).
    pub checksum: String,
    /// Deployment slot: `ostree.0`, `ostree.1`, ...
    pub slot: String,
    /// Whether this deployment is marked `(rollback)`.
    pub rollback: bool,
    /// Source ref spec when printed (e.g. `ostree-unverified:docker://...`).
    pub refspec: Option<String>,
}

/// A layer of RPM packages applied on top of the base commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// NEVRA-ish name or full rpm spec string.
    pub spec: String,
}

/// Parsed `rpm-ostree status` output.
#[derive(Debug, Default)]
pub struct OstreeStatus {
    pub state: DaemonState,
    /// Deployments in slot order (ostree.0 first).
    pub deployments: Vec<Deployment>,
    /// RPM layers listed under each deployment (flat, deduped).
    pub layers: Vec<Layer>,
    /// `UpdateTransaction` / transaction id when mid-update.
    pub transaction: Option<String>,
}

impl OstreeStatus {
    /// Currently booted deployment (the one the running kernel came
    /// from — slot of the running `/ostree/deploy/.../deploy` link is
    /// not visible in status output; callers pass it if known).
    pub fn current_slot(&self) -> Option<&str> {
        self.deployments.first().map(|d| d.slot.as_str())
    }

    /// Newest non-rollback deployment.
    pub fn latest(&self) -> Option<&Deployment> {
        self.deployments.iter().find(|d| !d.rollback)
    }

    /// Human summary lines.
    pub fn summary(&self) -> Vec<String> {
        let mut out = vec![format!(
            "state: {}",
            format!("{:?}", self.state).to_lowercase()
        )];
        for d in &self.deployments {
            out.push(format!(
                "{} {}{}",
                d.slot,
                &d.checksum[..d.checksum.len().min(12)],
                if d.rollback { " (rollback)" } else { "" }
            ));
        }
        if !self.layers.is_empty() {
            out.push(format!("layers: {}", self.layers.len()));
        }
        out
    }
}

fn is_checksum(tok: &str) -> bool {
    tok.len() >= 32 && tok.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse `rpm-ostree status` (or `status -v`) output.
///
/// Tolerant of the common layout:
/// ```text
/// State: idle
/// Deployments:
///   ostree-unverified:docker://example/img:latest
///                   abc123...  ostree.0
///                   def456...  ostree.1 (rollback)
///                   Layers:
///                     rpm-ostree-factory
/// ```
pub fn parse_status(text: &str) -> OstreeStatus {
    let mut st = OstreeStatus::default();
    let mut pending_refspec: Option<String> = None;
    let mut in_deployments = false;
    let mut in_layers = false;
    let mut layer_indent = usize::MAX;

    for raw in text.lines() {
        let line = raw.trim_end();
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(rest) = t.strip_prefix("State:") {
            st.state = DaemonState::parse(rest);
            continue;
        }
        if let Some(rest) = t.strip_prefix("Transaction:") {
            st.transaction = Some(rest.trim().to_string());
            continue;
        }
        if t == "Deployments:" {
            in_deployments = true;
            continue;
        }
        if t.starts_with("Updates:") || t.starts_with("Transaction") {
            in_deployments = false;
        }
        if !in_deployments {
            continue;
        }
        // refspec line: indented, contains ':' and no checksum
        if t.contains(':') && !is_checksum(t.split_whitespace().next().unwrap_or("")) {
            // e.g. "ostree-unverified:docker://..." or "ostree-image-signed:..."
            if t.split_whitespace().count() == 1 && (t.contains("://") || t.contains(":ostree")) {
                pending_refspec = Some(t.to_string());
                in_layers = false;
                continue;
            }
        }
        // deployment line: "<checksum> <slot> [(rollback)]"
        let toks: Vec<&str> = t.split_whitespace().collect();
        if toks.len() >= 2 && is_checksum(toks[0]) {
            let slot = toks[1].trim_end_matches(':').to_string();
            if slot.starts_with("ostree.") {
                st.deployments.push(Deployment {
                    checksum: toks[0].to_string(),
                    slot,
                    rollback: toks.contains(&"(rollback)"),
                    refspec: pending_refspec.take(),
                });
                in_layers = false;
                continue;
            }
        }
        // "Layers:" header then deeper-indented package specs
        let indent = line.len() - line.trim_start().len();
        if t == "Layers:" {
            in_layers = true;
            layer_indent = indent;
            continue;
        }
        if in_layers {
            if indent <= layer_indent {
                in_layers = false;
            } else {
                st.layers.push(Layer {
                    spec: t.to_string(),
                });
                continue;
            }
        }
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "State: idle
Deployments:
  ostree-unverified:docker://ghcr.io/example/image:latest
                   0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  ostree.0
                   fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210  ostree.1 (rollback)
                   Layers:
                     rpm-ostree-factory
                     docker
";

    #[test]
    fn parses_deployments() {
        let st = parse_status(SAMPLE);
        assert_eq!(st.state, DaemonState::Idle);
        assert_eq!(st.deployments.len(), 2);
        assert_eq!(st.deployments[0].slot, "ostree.0");
        assert!(!st.deployments[0].rollback);
        assert!(st.deployments[0].refspec.is_some());
        assert!(st.deployments[1].rollback);
        assert_eq!(st.layers.len(), 2);
        assert_eq!(st.current_slot(), Some("ostree.0"));
        assert_eq!(st.latest().unwrap().slot, "ostree.0");
    }

    #[test]
    fn busy_state_and_transaction() {
        let st = parse_status("State: busy\nTransaction: 42\nDeployments:\n");
        assert_eq!(st.state, DaemonState::Busy);
        assert_eq!(st.transaction.as_deref(), Some("42"));
    }

    #[test]
    fn empty_status() {
        let st = parse_status("");
        assert_eq!(st.state, DaemonState::Unknown);
        assert!(st.deployments.is_empty());
    }
}
