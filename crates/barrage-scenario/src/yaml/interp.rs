//! Environment-variable interpolation: `${env.NAME}` and `${env.NAME:-default}`.
//!
//! Performed before validation. Missing required vars produce a hard error.

use barrage_core::BarrageError;

pub trait EnvSource {
    fn get(&self, key: &str) -> Option<String>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct OsEnv;

impl EnvSource for OsEnv {
    fn get(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

/// Interpolate every `${env.FOO}` (and `${env.FOO:-default}`) occurrence in `s`.
pub fn interp(s: &str, env: &dyn EnvSource) -> Result<String, BarrageError> {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            // Find matching }
            let close = match s[i + 2..].find('}') {
                Some(idx) => i + 2 + idx,
                None => {
                    return Err(BarrageError::Config(format!(
                        "unterminated `${{` at byte {i}"
                    )));
                }
            };
            let inner = &s[i + 2..close];
            let resolved = resolve_var(inner, env)?;
            out.push_str(&resolved);
            i = close + 1;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    Ok(out)
}

fn resolve_var(spec: &str, env: &dyn EnvSource) -> Result<String, BarrageError> {
    let (name, default) = if let Some((n, d)) = spec.split_once(":-") {
        (n.trim(), Some(d))
    } else {
        (spec.trim(), None)
    };
    let prefix = "env.";
    let key = name.strip_prefix(prefix).ok_or_else(|| {
        BarrageError::Config(format!("unsupported interp `{spec}` — only env.NAME"))
    })?;
    if let Some(v) = env.get(key) {
        Ok(v)
    } else if let Some(d) = default {
        Ok(d.to_string())
    } else {
        Err(BarrageError::Config(format!(
            "env var `{key}` is not set and has no default"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Map(HashMap<String, String>);
    impl EnvSource for Map {
        fn get(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
    }

    fn env(pairs: &[(&str, &str)]) -> Map {
        Map(pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect())
    }

    #[test]
    fn no_vars_is_pass_through() {
        let r = interp("hello world", &env(&[])).unwrap();
        assert_eq!(r, "hello world");
    }

    #[test]
    fn substitutes_present_var() {
        let r = interp("Bearer ${env.TOKEN}", &env(&[("TOKEN", "abc")])).unwrap();
        assert_eq!(r, "Bearer abc");
    }

    #[test]
    fn substitutes_default_when_missing() {
        let r = interp("${env.NAME:-anon}", &env(&[])).unwrap();
        assert_eq!(r, "anon");
    }

    #[test]
    fn substitutes_present_over_default() {
        let r = interp("${env.NAME:-anon}", &env(&[("NAME", "real")])).unwrap();
        assert_eq!(r, "real");
    }

    #[test]
    fn missing_required_is_error() {
        let e = interp("Bearer ${env.MISSING}", &env(&[])).unwrap_err();
        assert!(e.to_string().contains("MISSING"), "{e}");
    }

    #[test]
    fn rejects_non_env_namespace() {
        let e = interp("${file.path}", &env(&[])).unwrap_err();
        assert!(e.to_string().contains("only env.NAME"), "{e}");
    }

    #[test]
    fn rejects_unterminated_brace() {
        let e = interp("${env.NAME unterminated", &env(&[])).unwrap_err();
        assert!(e.to_string().contains("unterminated"), "{e}");
    }

    #[test]
    fn multiple_vars_substituted() {
        let r = interp(
            "${env.A}-${env.B}-${env.C:-c}",
            &env(&[("A", "x"), ("B", "y")]),
        )
        .unwrap();
        assert_eq!(r, "x-y-c");
    }
}
