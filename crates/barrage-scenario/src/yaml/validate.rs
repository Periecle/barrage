//! Cross-field validator. Produces `ScenarioPlan` from `YamlConfig`.

use crate::check::{Check, CheckId, CheckKind, CheckOp, CheckValue};
use crate::plan::{
    ArrivalMode, HttpDefaults, HttpMethod, HttpVersion, LoadProfile, OutputCfg, ScenarioPlan,
    ScenarioSource, Stage, StageKind, VUserCount, WorkerCount, YamlPlan, YamlScenario,
};
use crate::weighted_alias::WeightedAlias;
use crate::yaml::schema::{
    AutoOrU32, AutoTag, YamlBody, YamlCheck, YamlConfig, YamlScenario as YamlScenarioRaw,
};
use barrage_core::{Authority, BarrageError, Easing};
use std::sync::Arc;
use std::time::Duration;

const SUPPORTED_SCHEMA_VERSION: u32 = 1;

pub fn validate(cfg: YamlConfig) -> Result<ScenarioPlan, BarrageError> {
    if cfg.schema_version != SUPPORTED_SCHEMA_VERSION {
        return Err(BarrageError::Config(format!(
            "schema_version {} unsupported; this binary supports v{SUPPORTED_SCHEMA_VERSION}",
            cfg.schema_version
        )));
    }
    if cfg.name.trim().is_empty() {
        return Err(BarrageError::Config("`name` must not be empty".into()));
    }
    if cfg.scenarios.is_empty() {
        return Err(BarrageError::Config(
            "at least one scenario is required".into(),
        ));
    }

    let target = Authority::parse(&cfg.target)?;
    let defaults = parse_defaults(&cfg.defaults.http)?;

    // ---- arrival mode + stages ----
    let arrival_mode = match cfg.load.arrival_mode.as_str() {
        "constant" => ArrivalMode::Constant,
        "closed" => ArrivalMode::Closed,
        other => {
            return Err(BarrageError::Config(format!(
                "unknown arrival_mode `{other}` (expected constant | closed)"
            )));
        }
    };

    if cfg.load.stages.is_empty() {
        return Err(BarrageError::Config(
            "load.stages must contain at least one entry".into(),
        ));
    }

    let mut stages = Vec::with_capacity(cfg.load.stages.len());
    for (i, s) in cfg.load.stages.iter().enumerate() {
        let duration = parse_humantime(&s.duration)
            .map_err(|e| BarrageError::Config(format!("stage {i} `{}`.duration: {e}", s.name)))?;
        if duration.is_zero() {
            return Err(BarrageError::Config(format!(
                "stage {i} `{}` duration must be > 0",
                s.name
            )));
        }
        let kind = match (arrival_mode, s.rps, s.from_rps, s.to_rps) {
            (ArrivalMode::Closed, Some(_), _, _)
            | (ArrivalMode::Closed, _, Some(_), _)
            | (ArrivalMode::Closed, _, _, Some(_)) => {
                return Err(BarrageError::Config(format!(
                    "stage {i} `{}`: closed arrival_mode forbids rps / from_rps / to_rps",
                    s.name
                )));
            }
            (ArrivalMode::Closed, None, None, None) => StageKind::Constant { rps: 0.0 },
            (ArrivalMode::Constant, Some(rps), None, None) => {
                if rps < 0.0 {
                    return Err(BarrageError::Config(format!(
                        "stage `{}`: rps must be non-negative",
                        s.name
                    )));
                }
                StageKind::Constant { rps }
            }
            (ArrivalMode::Constant, None, Some(from), Some(to)) => {
                if from < 0.0 || to < 0.0 {
                    return Err(BarrageError::Config(format!(
                        "stage `{}`: from_rps and to_rps must be non-negative",
                        s.name
                    )));
                }
                StageKind::Ramp {
                    from_rps: from,
                    to_rps: to,
                    easing: parse_easing(&s.easing)?,
                }
            }
            (ArrivalMode::Constant, _, _, _) => {
                return Err(BarrageError::Config(format!(
                    "stage `{}`: under arrival_mode=constant, set either `rps` or both `from_rps`+`to_rps`",
                    s.name
                )));
            }
        };
        stages.push(Stage {
            name: s.name.clone(),
            duration,
            kind,
        });
    }

    let workers = match cfg.load.workers {
        AutoOrU32::Word(AutoTag::Auto) => WorkerCount::Auto,
        AutoOrU32::Fixed(n) => {
            if n == 0 {
                return Err(BarrageError::Config("load.workers must be ≥ 1".into()));
            }
            WorkerCount::Fixed(
                u16::try_from(n)
                    .map_err(|_| BarrageError::Config(format!("load.workers={n} exceeds u16")))?,
            )
        }
    };
    let vusers = match cfg.load.vusers {
        AutoOrU32::Word(AutoTag::Auto) => VUserCount::Auto,
        AutoOrU32::Fixed(n) => {
            if n == 0 {
                return Err(BarrageError::Config("load.vusers must be ≥ 1".into()));
            }
            VUserCount::Fixed(n)
        }
    };

    let warmup = Duration::from_secs(u64::from(cfg.load.warmup_s));

    let load = LoadProfile {
        warmup,
        arrival_mode,
        workers,
        vusers,
        stages,
    };

    // ---- scenarios ----
    let mut scenarios = Vec::with_capacity(cfg.scenarios.len());
    let mut weights = Vec::with_capacity(cfg.scenarios.len());
    let mut seen_names = std::collections::HashSet::new();
    for (i, s) in cfg.scenarios.iter().enumerate() {
        if !seen_names.insert(s.name.clone()) {
            return Err(BarrageError::Config(format!(
                "scenario `{}` is declared more than once",
                s.name
            )));
        }
        let validated = parse_scenario(i, s)?;
        if s.weight == 0 || s.weight > 10_000 {
            return Err(BarrageError::Config(format!(
                "scenario `{}` weight {} must be in [1, 10000]",
                s.name, s.weight
            )));
        }
        weights.push(s.weight);
        scenarios.push(validated);
    }
    let alias = WeightedAlias::new(&weights);
    let yaml_plan = Arc::new(YamlPlan { scenarios, alias });

    let output = OutputCfg {
        summary: cfg.output.summary,
        json_path: cfg.output.json.as_ref().map(|j| j.path.clone()),
        include_histograms: cfg
            .output
            .json
            .as_ref()
            .is_some_and(|j| j.include_histograms),
        log_level: cfg.output.log_level,
    };

    let seed = cfg.load.seed.unwrap_or_else(|| {
        // Deterministic but distinct: hash the name.
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        cfg.name.hash(&mut h);
        h.finish()
    });

    Ok(ScenarioPlan {
        name: cfg.name,
        target,
        defaults,
        load,
        source: ScenarioSource::Yaml(yaml_plan),
        seed,
        output,
    })
}

fn parse_defaults(http: &crate::yaml::schema::YamlHttp) -> Result<HttpDefaults, BarrageError> {
    let version = match http.version.as_str() {
        "1.1" => HttpVersion::Http1_1,
        "2" => HttpVersion::Http2,
        "auto" => HttpVersion::Auto,
        other => {
            return Err(BarrageError::Config(format!(
                "defaults.http.version `{other}` unsupported (expected 1.1 | 2 | auto)"
            )));
        }
    };
    Ok(HttpDefaults {
        version,
        keep_alive: http.keep_alive,
        timeout: Duration::from_millis(http.timeout_ms),
        max_response_bytes: http.max_response_bytes,
    })
}

fn parse_easing(s: &str) -> Result<Easing, BarrageError> {
    match s {
        "linear" => Ok(Easing::Linear),
        "step" => Ok(Easing::Step),
        "exp" => Ok(Easing::Exp),
        other => Err(BarrageError::Config(format!(
            "easing `{other}` unsupported (expected linear | step | exp)"
        ))),
    }
}

fn parse_method(s: &str) -> Result<HttpMethod, BarrageError> {
    match s.to_ascii_uppercase().as_str() {
        "GET" => Ok(HttpMethod::Get),
        "POST" => Ok(HttpMethod::Post),
        "PUT" => Ok(HttpMethod::Put),
        "PATCH" => Ok(HttpMethod::Patch),
        "DELETE" => Ok(HttpMethod::Delete),
        "HEAD" => Ok(HttpMethod::Head),
        other => Err(BarrageError::Config(format!(
            "method `{other}` unsupported"
        ))),
    }
}

fn parse_humantime(s: &str) -> Result<Duration, BarrageError> {
    humantime::parse_duration(s.trim())
        .map_err(|e| BarrageError::Config(format!("invalid duration `{s}`: {e}")))
}

fn parse_scenario(i: usize, s: &YamlScenarioRaw) -> Result<YamlScenario, BarrageError> {
    if s.name.trim().is_empty() {
        return Err(BarrageError::Config(format!(
            "scenario {i}: name must not be empty"
        )));
    }
    let method = parse_method(&s.method)?;
    let body = match &s.body {
        None => None,
        Some(YamlBody::Inline(s)) => Some(s.clone().into_bytes()),
        Some(YamlBody::Tagged {
            kind,
            content,
            path,
        }) => match kind.as_str() {
            "inline" => content
                .as_ref()
                .map(|c| c.clone().into_bytes())
                .ok_or_else(|| BarrageError::Config("inline body missing `content`".into()))
                .map(Some)?,
            "file" => {
                let p = path
                    .as_ref()
                    .ok_or_else(|| BarrageError::Config("file body missing `path`".into()))?;
                Some(std::fs::read(p).map_err(|e| {
                    BarrageError::Config(format!("body file `{}`: {e}", p.display()))
                })?)
            }
            other => {
                return Err(BarrageError::Config(format!(
                    "body kind `{other}` unsupported (use `inline` or `file`)"
                )));
            }
        },
    };
    let think_time_ms = match &s.think_time_ms {
        None => None,
        Some(t) => {
            if t.min > t.max {
                return Err(BarrageError::Config(format!(
                    "scenario `{}`: think_time_ms.min must be <= max",
                    s.name
                )));
            }
            Some((t.min, t.max))
        }
    };

    let mut checks = Vec::with_capacity(s.checks.len());
    for (j, c) in s.checks.iter().enumerate() {
        checks.push(parse_check(j, c)?);
    }

    Ok(YamlScenario {
        name: s.name.clone(),
        weight: s.weight,
        method,
        path: s.path.clone(),
        headers: s
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        body,
        checks,
        think_time_ms,
    })
}

fn parse_check(j: usize, c: &YamlCheck) -> Result<Check, BarrageError> {
    let (op, value) = pick_op_value(c)?;
    let kind = match c.kind.as_str() {
        "status" => CheckKind::Status,
        "latency_ms" => CheckKind::LatencyMs,
        "header" => {
            let name = c
                .name
                .as_ref()
                .ok_or_else(|| {
                    BarrageError::Config(format!("check {j}: header check missing `name`"))
                })?
                .to_ascii_lowercase();
            CheckKind::Header { name_lower: name }
        }
        other => {
            return Err(BarrageError::Config(format!(
                "check {j}: unknown kind `{other}`"
            )));
        }
    };
    let label = match &kind {
        CheckKind::Status => format!("status_{op:?}_{value:?}").to_ascii_lowercase(),
        CheckKind::LatencyMs => format!("latency_ms_{op:?}_{value:?}").to_ascii_lowercase(),
        CheckKind::Header { name_lower } => {
            format!("header_{name_lower}_{op:?}_{value:?}").to_ascii_lowercase()
        }
    };
    Ok(Check {
        id: CheckId(u16::try_from(j).unwrap_or(u16::MAX)),
        label,
        kind,
        op,
        value,
    })
}

fn pick_op_value(c: &YamlCheck) -> Result<(CheckOp, CheckValue), BarrageError> {
    let mut found: Vec<(CheckOp, CheckValue)> = Vec::new();
    if let Some(v) = &c.eq {
        found.push((CheckOp::Eq, yaml_value_to_check(v)?));
    }
    if let Some(v) = &c.ne {
        found.push((CheckOp::Ne, yaml_value_to_check(v)?));
    }
    if let Some(v) = c.lt {
        found.push((CheckOp::Lt, CheckValue::U64(v)));
    }
    if let Some(v) = c.le {
        found.push((CheckOp::Le, CheckValue::U64(v)));
    }
    if let Some(v) = c.gt {
        found.push((CheckOp::Gt, CheckValue::U64(v)));
    }
    if let Some(v) = c.ge {
        found.push((CheckOp::Ge, CheckValue::U64(v)));
    }
    if let Some(v) = &c.contains {
        found.push((CheckOp::Contains, CheckValue::Str(v.clone())));
    }
    if found.is_empty() {
        return Err(BarrageError::Config(
            "check missing operand: provide one of eq/ne/lt/le/gt/ge/contains".into(),
        ));
    }
    if found.len() > 1 {
        return Err(BarrageError::Config(
            "check has more than one operand; pick one".into(),
        ));
    }
    Ok(found.remove(0))
}

fn yaml_value_to_check(v: &serde_yaml::Value) -> Result<CheckValue, BarrageError> {
    match v {
        serde_yaml::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Ok(CheckValue::U64(u))
            } else if let Some(i) = n.as_i64() {
                if i < 0 {
                    Err(BarrageError::Config(
                        "check value must be a non-negative integer".into(),
                    ))
                } else {
                    Ok(CheckValue::U64(i as u64))
                }
            } else {
                Err(BarrageError::Config(
                    "check value must be integer or string".into(),
                ))
            }
        }
        serde_yaml::Value::String(s) => Ok(CheckValue::Str(s.clone())),
        other => Err(BarrageError::Config(format!(
            "check value `{other:?}` not supported (use integer or string)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::{ArrivalMode, validate};
    use crate::plan::ScenarioSource;
    use crate::yaml::schema::{
        AutoOrU32, YamlConfig, YamlDefaults, YamlLoad, YamlOutput, YamlScenario, YamlStage,
    };
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn minimal_cfg() -> YamlConfig {
        YamlConfig {
            schema_version: 1,
            name: "t".into(),
            target: "http://localhost:8080".into(),
            defaults: YamlDefaults::default(),
            load: YamlLoad {
                warmup_s: 0,
                arrival_mode: "constant".into(),
                workers: AutoOrU32::Auto,
                vusers: AutoOrU32::Auto,
                stages: vec![YamlStage {
                    name: "s".into(),
                    duration: "1s".into(),
                    rps: Some(10.0),
                    from_rps: None,
                    to_rps: None,
                    easing: "linear".into(),
                }],
                seed: None,
            },
            scenarios: vec![YamlScenario {
                name: "g".into(),
                weight: 1,
                method: "GET".into(),
                path: "/".into(),
                headers: BTreeMap::new(),
                body: None,
                think_time_ms: None,
                checks: vec![],
            }],
            output: YamlOutput::default(),
        }
    }

    #[test]
    fn happy_path_validates() {
        let plan = validate(minimal_cfg()).unwrap();
        assert_eq!(plan.name, "t");
        assert_eq!(plan.load.stages.len(), 1);
    }

    #[test]
    fn rejects_unsupported_schema_version() {
        let mut c = minimal_cfg();
        c.schema_version = 2;
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("schema_version"), "{e}");
    }

    #[test]
    fn rejects_closed_with_rps() {
        let mut c = minimal_cfg();
        c.load.arrival_mode = "closed".into();
        c.load.stages[0].rps = Some(10.0);
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("forbids rps"), "{e}");
    }

    #[test]
    fn accepts_closed_without_rps() {
        let mut c = minimal_cfg();
        c.load.arrival_mode = "closed".into();
        c.load.stages[0].rps = None;
        let plan = validate(c).unwrap();
        assert_eq!(plan.load.arrival_mode, ArrivalMode::Closed);
    }

    #[test]
    fn rejects_zero_weight() {
        let mut c = minimal_cfg();
        c.scenarios[0].weight = 0;
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("weight"), "{e}");
    }

    #[test]
    fn rejects_excess_weight() {
        let mut c = minimal_cfg();
        c.scenarios[0].weight = 10_001;
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("weight"), "{e}");
    }

    #[test]
    fn rejects_zero_duration() {
        let mut c = minimal_cfg();
        c.load.stages[0].duration = "0s".into();
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("duration"), "{e}");
    }

    #[test]
    fn parses_humantime_complex() {
        let mut c = minimal_cfg();
        c.load.stages[0].duration = "1h30m".into();
        let plan = validate(c).unwrap();
        assert_eq!(plan.load.stages[0].duration, Duration::from_secs(5400));
    }

    #[test]
    fn plumbs_scenario_weight() {
        let mut c = minimal_cfg();
        c.scenarios[0].weight = 42;
        let plan = validate(c).unwrap();
        let ScenarioSource::Yaml(yaml) = &plan.source;
        assert_eq!(yaml.scenarios[0].weight, 42);
    }

    #[test]
    fn rejects_ramp_with_rps_and_from_to() {
        let mut c = minimal_cfg();
        c.load.stages[0].rps = Some(10.0);
        c.load.stages[0].from_rps = Some(0.0);
        c.load.stages[0].to_rps = Some(10.0);
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("set either"), "{e}");
    }

    #[test]
    fn rejects_duplicate_scenario_names() {
        let mut c = minimal_cfg();
        c.scenarios.push(YamlScenario {
            name: "g".into(),
            weight: 1,
            method: "GET".into(),
            path: "/2".into(),
            headers: BTreeMap::new(),
            body: None,
            think_time_ms: None,
            checks: vec![],
        });
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("declared more than once"), "{e}");
    }

    #[test]
    fn rejects_no_scenarios() {
        let mut c = minimal_cfg();
        c.scenarios.clear();
        let e = validate(c).unwrap_err();
        assert!(e.to_string().contains("at least one scenario"), "{e}");
    }
}
