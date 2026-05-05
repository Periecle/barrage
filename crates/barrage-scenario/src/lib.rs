//! barrage scenario engine: YAML schema, plan, validator, weighted-alias sampler.

pub mod check;
pub mod plan;
pub mod weighted_alias;
pub mod yaml;

pub use check::{Check, CheckId, CheckInput, CheckKind, CheckOp, CheckOutcome, CheckValue};
pub use plan::{
    ArrivalMode, HttpDefaults, HttpMethod, HttpVersion, LoadProfile, OutputCfg, ScenarioPlan,
    ScenarioSource, Stage, StageKind, VUserCount, WorkerCount, YamlPlan, YamlScenario,
};
pub use weighted_alias::WeightedAlias;
pub use yaml::load::{load_yaml, load_yaml_str};
