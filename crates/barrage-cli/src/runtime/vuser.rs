//! VUser loop: rate gate → scenario sample → http execute → record.

use barrage_core::{ErrorCategory, PollAction, TokenBucket};
use barrage_http::{Client, Method as HttpMethod, Request as HttpRequest};
use barrage_metrics::CoreMetrics;
use barrage_scenario::{
    ArrivalMode, CheckInput, CheckOutcome, HttpMethod as ScenarioMethod, ScenarioPlan,
    ScenarioSource, YamlScenario,
};
use rand::SeedableRng;
use rand_xoshiro::Xoshiro256PlusPlus;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug)]
pub(crate) struct VUserShared {
    pub plan: Arc<ScenarioPlan>,
    pub client: Rc<Client>,
    pub metrics: Rc<RefCell<CoreMetrics>>,
    pub bucket: Rc<RefCell<TokenBucket>>,
    pub phase_idx: Rc<Cell<u16>>,
    pub current_rps: Rc<Cell<f64>>,
    pub local_shutdown: Rc<Cell<bool>>,
}

pub(crate) async fn vuser_loop(shared: Rc<VUserShared>, core_id: u16, vuser_id: u32) {
    let seed = shared
        .plan
        .seed
        .wrapping_add(u64::from(core_id) << 32)
        .wrapping_add(u64::from(vuser_id));
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);

    let yaml_plan = match &shared.plan.source {
        ScenarioSource::Yaml(p) => p.clone(),
    };
    let arrival_mode = shared.plan.load.arrival_mode;

    while !shared.local_shutdown.get() {
        // Rate gate (open mode only). Poll the bucket synchronously, then
        // sleep without holding the RefMut — holding a borrow across an
        // `.await` would panic other VUsers borrowing the same bucket.
        let intended_at_ns = match arrival_mode {
            ArrivalMode::Constant => {
                let (action, intended_at_ns) = {
                    let mut b = shared.bucket.borrow_mut();
                    b.poll_acquire(barrage_core::now_ns())
                };
                if let PollAction::SleepFor(ns) = action {
                    monoio::time::sleep(Duration::from_nanos(ns)).await;
                }
                intended_at_ns
            }
            ArrivalMode::Closed => barrage_core::now_ns(),
        };
        // Re-check shutdown after gate.
        if shared.local_shutdown.get() {
            break;
        }

        // Sample scenario (Walker's alias). Per-VUser RNG so weight
        // distribution is statistically correct across the core.
        let idx = yaml_plan.alias.sample(&mut rng);
        let scenario = &yaml_plan.scenarios[idx];
        let phase = shared.phase_idx.get();
        let key = (phase, idx as u16);

        // Build the http::Request.
        let req = build_request(&shared.plan, scenario);

        let sent_ns = barrage_core::now_ns();
        let result = shared.client.execute(&req).await;
        let received_ns = barrage_core::now_ns();
        let service_us = (received_ns.saturating_sub(sent_ns)) / 1_000;
        let intended_us = (received_ns.saturating_sub(intended_at_ns)) / 1_000;

        match result {
            Ok(resp) => {
                let expected_interval = match arrival_mode {
                    ArrivalMode::Constant => {
                        let rps = shared.current_rps.get();
                        if rps > 0.0 {
                            Some((1_000_000.0 / rps) as u64)
                        } else {
                            None
                        }
                    }
                    ArrivalMode::Closed => None,
                };
                shared.metrics.borrow_mut().record_request(
                    key,
                    service_us,
                    intended_us,
                    expected_interval,
                );
                shared.metrics.borrow_mut().record_bytes(
                    req.body.as_ref().map_or(0, |b| b.len() as u64),
                    resp.body.len() as u64,
                );
                evaluate_checks(&shared, key, scenario, &resp, service_us);
            }
            Err(e) => {
                shared.metrics.borrow_mut().record_error(key, e.category);
            }
        }

        // Closed-mode think time.
        if matches!(arrival_mode, ArrivalMode::Closed) {
            #[allow(clippy::collapsible_if)]
            if let Some((min_ms, max_ms)) = scenario.think_time_ms {
                let span = max_ms.saturating_sub(min_ms);
                let extra = if span == 0 {
                    0
                } else {
                    use rand::RngExt;
                    rng.random_range(0..=span)
                };
                let total = min_ms.saturating_add(extra);
                if total > 0 {
                    monoio::time::sleep(Duration::from_millis(u64::from(total))).await;
                }
            }
        }
    }
}

fn build_request(plan: &ScenarioPlan, scenario: &YamlScenario) -> HttpRequest {
    let method = match scenario.method {
        ScenarioMethod::Get => HttpMethod::Get,
        ScenarioMethod::Post => HttpMethod::Post,
        ScenarioMethod::Put => HttpMethod::Put,
        ScenarioMethod::Patch => HttpMethod::Patch,
        ScenarioMethod::Delete => HttpMethod::Delete,
        ScenarioMethod::Head => HttpMethod::Head,
    };
    let mut req = HttpRequest::new(plan.target.clone(), method, scenario.path.clone())
        .timeout(plan.defaults.timeout);
    for (n, v) in &scenario.headers {
        req = req.header(n.clone(), v.clone());
    }
    if let Some(body) = &scenario.body {
        req = req.body(body.clone());
    }
    req
}

fn evaluate_checks(
    shared: &VUserShared,
    key: (u16, u16),
    scenario: &YamlScenario,
    resp: &barrage_http::Response,
    service_us: u64,
) {
    if scenario.checks.is_empty() {
        return;
    }
    let latency_ms = u32::try_from(service_us / 1000).unwrap_or(u32::MAX);
    let input = CheckInput {
        status: resp.status,
        latency_ms,
        headers: &resp.headers,
    };
    for check in &scenario.checks {
        let outcome = check.evaluate(&input);
        shared
            .metrics
            .borrow_mut()
            .record_check(key, check.id.0, outcome == CheckOutcome::Pass);
    }
    let _ = ErrorCategory::Cancelled; // marker: imported for record_error elsewhere
}
