//! Raw `serde::Deserialize` structs matching the design's YAML schema (§6.2).
//!
//! These are deliberately permissive (using `String` for durations and a single
//! `Number`-like enum for status); validation lives in `validate.rs`.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlConfig {
    pub schema_version: u32,
    pub name: String,
    pub target: String,
    #[serde(default)]
    pub defaults: YamlDefaults,
    pub load: YamlLoad,
    pub scenarios: Vec<YamlScenario>,
    #[serde(default)]
    pub output: YamlOutput,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlDefaults {
    #[serde(default)]
    pub http: YamlHttp,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlHttp {
    #[serde(default = "default_http_version")]
    pub version: String,
    #[serde(default = "default_true")]
    pub keep_alive: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_resp")]
    pub max_response_bytes: u64,
}

impl Default for YamlHttp {
    fn default() -> Self {
        Self {
            version: default_http_version(),
            keep_alive: true,
            timeout_ms: default_timeout_ms(),
            max_response_bytes: default_max_resp(),
        }
    }
}

fn default_http_version() -> String {
    "1.1".into()
}
const fn default_true() -> bool {
    true
}
const fn default_timeout_ms() -> u64 {
    30_000
}
const fn default_max_resp() -> u64 {
    10 * 1024 * 1024
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlLoad {
    #[serde(default)]
    pub warmup_s: u32,
    #[serde(default = "default_arrival")]
    pub arrival_mode: String, // "constant" | "closed"
    #[serde(default = "default_auto")]
    pub workers: AutoOrU32,
    #[serde(default = "default_auto")]
    pub vusers: AutoOrU32,
    pub stages: Vec<YamlStage>,
    #[serde(default)]
    pub seed: Option<u64>,
}

fn default_arrival() -> String {
    "constant".into()
}
fn default_auto() -> AutoOrU32 {
    AutoOrU32::Auto
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(untagged)]
pub enum AutoOrU32 {
    Fixed(u32),
    Word(AutoTag),
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum AutoTag {
    Auto,
}

impl AutoOrU32 {
    #[allow(non_upper_case_globals)]
    pub const Auto: Self = Self::Word(AutoTag::Auto);
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlStage {
    pub name: String,
    pub duration: String,
    #[serde(default)]
    pub rps: Option<f64>,
    #[serde(default)]
    pub from_rps: Option<f64>,
    #[serde(default)]
    pub to_rps: Option<f64>,
    #[serde(default = "default_easing")]
    pub easing: String,
}

fn default_easing() -> String {
    "linear".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlScenario {
    pub name: String,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_method")]
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<YamlBody>,
    #[serde(default)]
    pub think_time_ms: Option<YamlThink>,
    #[serde(default)]
    pub checks: Vec<YamlCheck>,
}

const fn default_weight() -> u32 {
    1
}
fn default_method() -> String {
    "GET".into()
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum YamlBody {
    Inline(String),
    Tagged {
        kind: String,
        content: Option<String>,
        path: Option<PathBuf>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlThink {
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlCheck {
    pub kind: String, // "status" | "latency_ms" | "header"
    #[serde(default)]
    pub name: Option<String>, // for header
    #[serde(default)]
    pub eq: Option<serde_yaml::Value>,
    #[serde(default)]
    pub ne: Option<serde_yaml::Value>,
    #[serde(default)]
    pub lt: Option<u64>,
    #[serde(default)]
    pub le: Option<u64>,
    #[serde(default)]
    pub gt: Option<u64>,
    #[serde(default)]
    pub ge: Option<u64>,
    #[serde(default)]
    pub contains: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlOutput {
    #[serde(default = "default_true")]
    pub summary: bool,
    #[serde(default)]
    pub json: Option<YamlJsonOutput>,
    #[serde(default = "default_log_level")]
    pub log_level: String,
}

fn default_log_level() -> String {
    "info".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YamlJsonOutput {
    pub path: PathBuf,
    #[serde(default)]
    pub include_histograms: bool,
}
