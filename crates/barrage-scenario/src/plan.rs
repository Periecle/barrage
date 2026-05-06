//! Canonical internal representation of a scenario.
//!
//! Both YAML and (future) Lua compile to `ScenarioPlan`. After construction it
//! is immutable; phase changes flow through the control channel, not via
//! mutating the plan.

use crate::check::Check;
use crate::weighted_alias::WeightedAlias;
use barrage_core::{Authority, Easing, Phase, PhaseId, PhaseKind};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpVersion {
    Http1_1,
    Http2,
    Auto,
}

#[derive(Debug, Clone)]
pub struct HttpDefaults {
    pub version: HttpVersion,
    pub keep_alive: bool,
    pub timeout: Duration,
    pub max_response_bytes: u64,
}

impl Default for HttpDefaults {
    fn default() -> Self {
        Self {
            version: HttpVersion::Http1_1,
            keep_alive: true,
            timeout: Duration::from_secs(30),
            max_response_bytes: 10 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrivalMode {
    Constant,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerCount {
    Auto,
    Fixed(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VUserCount {
    Auto,
    Fixed(u32),
}

#[derive(Debug, Clone)]
pub struct LoadProfile {
    pub warmup: Duration,
    pub arrival_mode: ArrivalMode,
    pub workers: WorkerCount,
    pub vusers: VUserCount,
    pub stages: Vec<Stage>,
}

#[derive(Debug, Clone)]
pub struct Stage {
    pub name: String,
    pub duration: Duration,
    pub kind: StageKind,
}

#[derive(Debug, Clone, Copy)]
pub enum StageKind {
    /// Fixed rate.
    Constant { rps: f64 },
    /// Ramp `from_rps` → `to_rps`.
    Ramp {
        from_rps: f64,
        to_rps: f64,
        easing: Easing,
    },
}

#[derive(Debug, Clone)]
pub enum ScenarioSource {
    Yaml(Arc<YamlPlan>),
}

/// Resolved YAML scenario set.
#[derive(Debug)]
pub struct YamlPlan {
    pub scenarios: Vec<YamlScenario>,
    pub alias: WeightedAlias,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
}

impl HttpMethod {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
        }
    }
}

#[derive(Debug)]
pub struct YamlScenario {
    pub name: String,
    pub weight: u32,
    pub method: HttpMethod,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub checks: Vec<Check>,
    pub think_time_ms: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct OutputCfg {
    pub summary: bool,
    pub json_path: Option<std::path::PathBuf>,
    pub include_histograms: bool,
    pub log_level: String,
}

impl Default for OutputCfg {
    fn default() -> Self {
        Self {
            summary: true,
            json_path: None,
            include_histograms: false,
            log_level: "info".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScenarioPlan {
    pub name: String,
    pub target: Authority,
    pub defaults: HttpDefaults,
    pub load: LoadProfile,
    pub source: ScenarioSource,
    pub seed: u64,
    pub output: OutputCfg,
}

impl ScenarioPlan {
    /// Convert stage definitions into a flat phase list, including warmup if
    /// configured. Stages keep their declared name; warmup is inserted as
    /// phase 0 and named "warmup".
    #[must_use]
    pub fn phases(&self) -> Vec<Phase> {
        let mut phases = Vec::with_capacity(self.load.stages.len() + 1);
        if !self.load.warmup.is_zero() {
            phases.push(Phase {
                id: PhaseId(0),
                name: "warmup".into(),
                kind: PhaseKind::Warmup,
                duration: self.load.warmup,
            });
        }
        for (i, stage) in self.load.stages.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let id = PhaseId((phases.len() as u16).max(i as u16));
            let kind = match stage.kind {
                StageKind::Constant { rps } => PhaseKind::Constant { rps },
                StageKind::Ramp {
                    from_rps,
                    to_rps,
                    easing,
                } => PhaseKind::Ramp {
                    from_rps,
                    to_rps,
                    easing,
                },
            };
            phases.push(Phase {
                id,
                name: stage.name.clone(),
                kind,
                duration: stage.duration,
            });
        }
        // Re-index ids contiguously.
        for (i, p) in phases.iter_mut().enumerate() {
            p.id = PhaseId(u16::try_from(i).unwrap_or(u16::MAX));
        }
        phases
    }
}
