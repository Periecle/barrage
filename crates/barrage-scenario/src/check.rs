//! Scenario checks. Failures are counted, never abort the VUser (design §11).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CheckId(pub u16);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckKind {
    Status,
    LatencyMs,
    /// Header name is stored lowercase (matched case-insensitively).
    Header {
        name_lower: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckValue {
    U64(u64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub id: CheckId,
    pub label: String,
    pub kind: CheckKind,
    pub op: CheckOp,
    pub value: CheckValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    Pass,
    Fail,
}

/// Inputs visible to a check evaluator.
///
/// Headers are passed as a slice of `(name_lower, value)` so the caller can
/// build them once per response and reuse for all checks. Multiple values for
/// the same header name are joined with `, ` upstream (HTTP/1.1 §4.2).
#[derive(Debug)]
pub struct CheckInput<'a> {
    pub status: u16,
    pub latency_ms: u32,
    pub headers: &'a [(String, String)],
}

impl Check {
    #[must_use]
    pub fn evaluate(&self, input: &CheckInput<'_>) -> CheckOutcome {
        match &self.kind {
            CheckKind::Status => match &self.value {
                CheckValue::U64(v) => cmp_u64(u64::from(input.status), self.op, *v),
                CheckValue::Str(_) => CheckOutcome::Fail,
            },
            CheckKind::LatencyMs => match &self.value {
                CheckValue::U64(v) => cmp_u64(u64::from(input.latency_ms), self.op, *v),
                CheckValue::Str(_) => CheckOutcome::Fail,
            },
            CheckKind::Header { name_lower } => {
                let actual = input
                    .headers
                    .iter()
                    .find(|(n, _)| {
                        n.len() == name_lower.len() && n.eq_ignore_ascii_case(name_lower)
                    })
                    .map(|(_, v)| v.as_str());
                match (&self.value, actual) {
                    (CheckValue::Str(want), Some(got)) => cmp_str(got, self.op, want),
                    _ => CheckOutcome::Fail,
                }
            }
        }
    }
}

fn cmp_u64(a: u64, op: CheckOp, b: u64) -> CheckOutcome {
    let ok = match op {
        CheckOp::Eq => a == b,
        CheckOp::Ne => a != b,
        CheckOp::Lt => a < b,
        CheckOp::Le => a <= b,
        CheckOp::Gt => a > b,
        CheckOp::Ge => a >= b,
        CheckOp::Contains => false,
    };
    bool_to_outcome(ok)
}

fn cmp_str(a: &str, op: CheckOp, b: &str) -> CheckOutcome {
    let ok = match op {
        CheckOp::Eq => a == b,
        CheckOp::Ne => a != b,
        CheckOp::Contains => a.contains(b),
        _ => false,
    };
    bool_to_outcome(ok)
}

const fn bool_to_outcome(ok: bool) -> CheckOutcome {
    if ok {
        CheckOutcome::Pass
    } else {
        CheckOutcome::Fail
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(status: u16, latency_ms: u32, headers: &[(String, String)]) -> CheckInput<'_> {
        CheckInput {
            status,
            latency_ms,
            headers,
        }
    }

    #[test]
    fn status_eq() {
        let c = Check {
            id: CheckId(0),
            label: "ok".into(),
            kind: CheckKind::Status,
            op: CheckOp::Eq,
            value: CheckValue::U64(200),
        };
        assert_eq!(c.evaluate(&input(200, 0, &[])), CheckOutcome::Pass);
        assert_eq!(c.evaluate(&input(500, 0, &[])), CheckOutcome::Fail);
    }

    #[test]
    fn latency_lt() {
        let c = Check {
            id: CheckId(1),
            label: "fast".into(),
            kind: CheckKind::LatencyMs,
            op: CheckOp::Lt,
            value: CheckValue::U64(500),
        };
        assert_eq!(c.evaluate(&input(200, 100, &[])), CheckOutcome::Pass);
        assert_eq!(c.evaluate(&input(200, 600, &[])), CheckOutcome::Fail);
    }

    #[test]
    fn header_eq() {
        let c = Check {
            id: CheckId(2),
            label: "api-version".into(),
            kind: CheckKind::Header {
                name_lower: "x-api-version".into(),
            },
            op: CheckOp::Eq,
            value: CheckValue::Str("1".into()),
        };
        let yes = vec![("x-api-version".into(), "1".into())];
        let other = vec![("x-api-version".into(), "2".into())];
        let none: Vec<(String, String)> = Vec::new();
        assert_eq!(c.evaluate(&input(200, 0, &yes)), CheckOutcome::Pass);
        assert_eq!(c.evaluate(&input(200, 0, &none)), CheckOutcome::Fail);
        assert_eq!(c.evaluate(&input(200, 0, &other)), CheckOutcome::Fail);
    }

    #[test]
    fn header_contains() {
        let c = Check {
            id: CheckId(3),
            label: "ct".into(),
            kind: CheckKind::Header {
                name_lower: "content-type".into(),
            },
            op: CheckOp::Contains,
            value: CheckValue::Str("json".into()),
        };
        let json = vec![(
            "content-type".into(),
            "application/json; charset=utf-8".into(),
        )];
        assert_eq!(c.evaluate(&input(200, 0, &json)), CheckOutcome::Pass);
    }
}
