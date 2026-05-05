//! Top-level YAML loader: parse → interpolate → validate → `ScenarioPlan`.

use crate::plan::ScenarioPlan;
use crate::yaml::interp::{interp, EnvSource, OsEnv};
use crate::yaml::schema::YamlConfig;
use crate::yaml::validate::validate;
use barrage_core::BarrageError;
use std::path::Path;

pub fn load_yaml(path: &Path) -> Result<ScenarioPlan, BarrageError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| BarrageError::Config(format!("read {}: {e}", path.display())))?;
    load_yaml_str(&raw, &OsEnv)
}

pub fn load_yaml_str(raw: &str, env: &dyn EnvSource) -> Result<ScenarioPlan, BarrageError> {
    let interpolated = interp(raw, env)?;
    let cfg: YamlConfig = serde_yaml::from_str(&interpolated)
        .map_err(|e| BarrageError::Config(format!("yaml parse: {e}")))?;
    validate(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::interp::EnvSource;
    use std::collections::HashMap;

    struct Map(HashMap<String, String>);
    impl EnvSource for Map {
        fn get(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
    }

    const MINIMAL: &str = r#"
schema_version: 1
name: smoke
target: "http://127.0.0.1:8080"
load:
  warmup_s: 1
  arrival_mode: constant
  workers: auto
  stages:
    - { name: steady, duration: "5s", rps: 100 }
scenarios:
  - { name: get, weight: 1, method: GET, path: "/" }
"#;

    #[test]
    fn loads_minimal() {
        let plan = load_yaml_str(MINIMAL, &Map(HashMap::new())).unwrap();
        assert_eq!(plan.name, "smoke");
        assert_eq!(plan.load.stages.len(), 1);
        assert_eq!(plan.load.stages[0].name, "steady");
    }

    #[test]
    fn applies_env_interp() {
        let s = r#"
schema_version: 1
name: smoke
target: "${env.URL}"
load:
  warmup_s: 0
  arrival_mode: constant
  workers: auto
  stages:
    - { name: steady, duration: "1s", rps: 10 }
scenarios:
  - name: g
    weight: 1
    method: GET
    path: "/"
    headers:
      Authorization: "Bearer ${env.TOKEN:-anon}"
"#;
        let env = Map([("URL".into(), "http://x:1".into())].into_iter().collect());
        let plan = load_yaml_str(s, &env).unwrap();
        assert_eq!(plan.target.host, "x");
    }

    #[test]
    fn rejects_unknown_field() {
        let bad = r#"
schema_version: 1
name: smoke
target: "http://127.0.0.1:8080"
load:
  warmup_s: 0
  arrival_mode: constant
  workers: auto
  bogus_key: 1
  stages:
    - { name: s, duration: 1s, rps: 1 }
scenarios:
  - { name: g, weight: 1, method: GET, path: "/" }
"#;
        let e = load_yaml_str(bad, &Map(HashMap::new())).unwrap_err();
        assert!(e.to_string().contains("yaml parse"), "{e}");
    }

    #[test]
    fn rejects_missing_env_var() {
        let s = r#"
schema_version: 1
name: smoke
target: "${env.UNSET_VAR_XYZ}"
load:
  warmup_s: 0
  arrival_mode: constant
  workers: auto
  stages:
    - { name: s, duration: 1s, rps: 1 }
scenarios:
  - { name: g, weight: 1, method: GET, path: "/" }
"#;
        let e = load_yaml_str(s, &Map(HashMap::new())).unwrap_err();
        assert!(e.to_string().contains("UNSET_VAR_XYZ"), "{e}");
    }
}
