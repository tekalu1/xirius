//! `design-lint.toml`（ワークスペースの根）。
//!
//! ```toml
//! # 規則の持ち主の crate。この中は検査しない。
//! design_crates = ["xirius-design", "xirius-design-lint"]
//!
//! # 一時的に外す crate。理由が要る。直したら消す。
//! [[exempt]]
//! crate = "xirius-ui"
//! reason = "…"
//!
//! # 画面が再生機の中身に触ってよい、曲を持つ PC だけの仕事（owner-reads）。数はぴったり。
//! [[host_only]]
//! file = "crates/xirius-ui/src/saving.rs"
//! count = 3
//! reason = "…"
//! ```

use std::fs;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_design_crates")]
    pub design_crates: Vec<String>,
    /// `tests/` も検査するか。
    #[serde(default)]
    pub include_tests: bool,
    #[serde(default)]
    pub exempt: Vec<Exempt>,
    #[serde(default)]
    pub host_only: Vec<HostOnly>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exempt {
    #[serde(rename = "crate")]
    pub krate: String,
    pub reason: String,
}

/// 画面のファイルのうち、再生機の中身（`host()`・`host_mut()`）に触ってよい所と、その数。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostOnly {
    /// ワークスペースの根からのパス（`/` で区切る）。
    pub file: String,
    pub count: usize,
    pub reason: String,
}

fn default_design_crates() -> Vec<String> {
    vec!["xirius-design".into(), "xirius-design-lint".into()]
}

impl Default for Config {
    fn default() -> Self {
        Config {
            design_crates: default_design_crates(),
            include_tests: false,
            exempt: Vec::new(),
            host_only: Vec::new(),
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        for e in &config.exempt {
            if e.reason.trim().is_empty() {
                return Err(format!("exempt の `{}` に理由が無い", e.krate));
            }
        }
        for h in &config.host_only {
            if h.reason.trim().is_empty() {
                return Err(format!("host_only の `{}` に理由が無い", h.file));
            }
            if h.count == 0 {
                return Err(format!("host_only の `{}` の数が 0（消す）", h.file));
            }
        }
        Ok(config)
    }

    /// ファイルが無ければ既定の設定。
    pub fn load(path: &Path) -> Result<Config, String> {
        match fs::read_to_string(path) {
            Ok(text) => Config::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}
