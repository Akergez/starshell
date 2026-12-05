use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, Bounds, DisplayId, Pixels, PlatformDisplay};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum DisplayKey {
    Output(String),
    Anonymous(DisplayId),
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayCandidate {
    id: DisplayId,
    bounds: Bounds<Pixels>,
}

impl DisplayCandidate {
    pub fn id(&self) -> DisplayId {
        self.id
    }

    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}

#[derive(Clone, Debug)]
pub struct DisplayTarget {
    key: DisplayKey,
    selected: DisplayCandidate,
    candidates: Vec<DisplayCandidate>,
}

impl DisplayTarget {
    pub fn key(&self) -> &DisplayKey {
        &self.key
    }

    pub fn selected(&self) -> DisplayCandidate {
        self.selected
    }

    pub fn candidates(&self) -> &[DisplayCandidate] {
        &self.candidates
    }

    pub fn candidate(&self, id: DisplayId) -> Option<DisplayCandidate> {
        self.candidates
            .iter()
            .copied()
            .find(|candidate| candidate.id == id)
    }
}

#[derive(Clone, Copy)]
struct RejectedDisplay {
    failed_at: Instant,
    failures: u32,
}

#[derive(Default)]
pub struct DisplayFailures {
    rejected: HashMap<DisplayKey, HashMap<DisplayId, RejectedDisplay>>,
}

impl DisplayFailures {
    pub fn candidate(
        &self,
        target: &DisplayTarget,
        now: Instant,
        retry_after: Duration,
    ) -> Option<DisplayCandidate> {
        let rejected = self.rejected.get(&target.key);
        if let Some(candidate) =
            target.candidates.iter().copied().find(|candidate| {
                rejected.is_none_or(|rejected| !rejected.contains_key(&candidate.id))
            })
        {
            return Some(candidate);
        }

        target
            .candidates
            .iter()
            .copied()
            .filter_map(|candidate| {
                let failure = rejected?.get(&candidate.id)?;
                let exponent = failure.failures.saturating_sub(1).min(6);
                let delay = retry_after
                    .saturating_mul(1 << exponent)
                    .min(Duration::from_secs(60));
                (now.duration_since(failure.failed_at) >= delay).then_some((candidate, *failure))
            })
            .min_by_key(|(_, failure)| failure.failed_at)
            .map(|(candidate, _)| candidate)
    }

    pub fn record_failure(&mut self, key: &DisplayKey, display: DisplayId, now: Instant) {
        self.rejected
            .entry(key.clone())
            .or_default()
            .entry(display)
            .and_modify(|failure| {
                failure.failed_at = now;
                failure.failures = failure.failures.saturating_add(1);
            })
            .or_insert(RejectedDisplay {
                failed_at: now,
                failures: 1,
            });
    }

    pub fn record_presented(&mut self, key: &DisplayKey) {
        self.rejected.remove(key);
    }

    pub fn retain(&mut self, targets: &[DisplayTarget]) {
        self.rejected.retain(|key, rejected| {
            let Some(target) = targets.iter().find(|target| target.key() == key) else {
                return false;
            };
            rejected.retain(|display, _| target.candidate(*display).is_some());
            !rejected.is_empty()
        });
    }

    pub fn clear(&mut self) {
        self.rejected.clear();
    }
}

pub fn display_targets(cx: &App) -> Vec<DisplayTarget> {
    let displays = cx
        .displays()
        .into_iter()
        .map(|display| RawDisplay {
            key: display_key(&*display),
            candidate: DisplayCandidate {
                id: display.id(),
                bounds: display.bounds(),
            },
        })
        .collect();
    collect_targets(displays)
}

pub fn primary_display_target(cx: &App) -> Option<DisplayTarget> {
    let primary_key = cx.primary_display().map(|display| display_key(&*display));
    let targets = display_targets(cx);
    primary_key
        .and_then(|key| targets.iter().find(|target| target.key == key).cloned())
        .or_else(|| targets.into_iter().next())
}

pub fn display_target(cx: &App, display: Option<DisplayId>) -> Option<DisplayTarget> {
    match display {
        Some(display) => display_targets(cx)
            .into_iter()
            .find(|target| target.candidate(display).is_some()),
        None => primary_display_target(cx),
    }
}

fn display_key(display: &dyn PlatformDisplay) -> DisplayKey {
    display.uuid().map_or_else(
        |_| DisplayKey::Anonymous(display.id()),
        |uuid| DisplayKey::Output(uuid.to_string()),
    )
}

#[derive(Clone)]
struct RawDisplay {
    key: DisplayKey,
    candidate: DisplayCandidate,
}

fn collect_targets(displays: Vec<RawDisplay>) -> Vec<DisplayTarget> {
    let mut grouped: HashMap<DisplayKey, Vec<DisplayCandidate>> = HashMap::new();
    for display in displays {
        grouped
            .entry(display.key)
            .or_default()
            .push(display.candidate);
    }

    let mut targets: Vec<_> = grouped
        .into_iter()
        .filter_map(|(key, mut candidates)| {
            candidates.sort_by_key(|candidate| std::cmp::Reverse(u64::from(candidate.id)));
            let selected = candidates.first().copied()?;
            Some(DisplayTarget {
                key,
                selected,
                candidates,
            })
        })
        .collect();
    targets.sort_by_key(|target| u64::from(target.selected.id));
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: u64, output: Option<&str>) -> RawDisplay {
        RawDisplay {
            key: output.map_or_else(
                || DisplayKey::Anonymous(DisplayId::new(id)),
                |output| DisplayKey::Output(output.to_string()),
            ),
            candidate: DisplayCandidate {
                id: DisplayId::new(id),
                bounds: Bounds {
                    origin: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                    size: gpui::size(gpui::px(1920.0), gpui::px(1080.0)),
                },
            },
        }
    }

    fn target(outputs: &[RawDisplay]) -> DisplayTarget {
        collect_targets(outputs.to_vec()).remove(0)
    }

    #[test]
    fn duplicate_outputs_select_newest_wayland_object() {
        let target = target(&[display(4, Some("DP-1")), display(312, Some("DP-1"))]);

        assert_eq!(target.selected().id(), DisplayId::new(312));
        assert_eq!(target.candidates().len(), 2);
    }

    #[test]
    fn distinct_outputs_remain_separate() {
        let targets = collect_targets(vec![display(4, Some("DP-1")), display(5, Some("DP-2"))]);

        assert_eq!(targets.len(), 2);
    }

    #[test]
    fn anonymous_outputs_remain_separate() {
        let targets = collect_targets(vec![display(4, None), display(5, None)]);

        assert_eq!(targets.len(), 2);
    }

    #[test]
    fn failed_candidate_falls_back_to_duplicate() {
        let target = target(&[display(4, Some("DP-1")), display(312, Some("DP-1"))]);
        let now = Instant::now();
        let mut failures = DisplayFailures::default();
        failures.record_failure(target.key(), DisplayId::new(312), now);

        let candidate = failures.candidate(&target, now, Duration::from_secs(5));

        assert_eq!(
            candidate.map(|candidate| candidate.id()),
            Some(DisplayId::new(4))
        );
    }

    #[test]
    fn recent_failure_is_not_retried_when_all_candidates_failed() {
        let target = target(&[display(312, Some("DP-1"))]);
        let now = Instant::now();
        let mut failures = DisplayFailures::default();
        failures.record_failure(target.key(), DisplayId::new(312), now);

        let candidate = failures.candidate(&target, now, Duration::from_secs(5));

        assert!(candidate.is_none());
    }

    #[test]
    fn failed_candidate_becomes_available_after_retry_delay() {
        let target = target(&[display(312, Some("DP-1"))]);
        let failed_at = Instant::now();
        let mut failures = DisplayFailures::default();
        failures.record_failure(target.key(), DisplayId::new(312), failed_at);

        let candidate = failures.candidate(
            &target,
            failed_at + Duration::from_secs(5),
            Duration::from_secs(5),
        );

        assert_eq!(
            candidate.map(|candidate| candidate.id()),
            Some(DisplayId::new(312))
        );
    }

    #[test]
    fn repeated_failures_increase_retry_delay() {
        let target = target(&[display(312, Some("DP-1"))]);
        let failed_at = Instant::now();
        let retry_after = Duration::from_secs(5);
        let mut failures = DisplayFailures::default();
        failures.record_failure(target.key(), DisplayId::new(312), failed_at);
        assert!(
            failures
                .candidate(&target, failed_at + retry_after, retry_after)
                .is_some()
        );
        failures.record_failure(target.key(), DisplayId::new(312), failed_at + retry_after);

        assert!(
            failures
                .candidate(&target, failed_at + retry_after * 2, retry_after)
                .is_none()
        );
        assert!(
            failures
                .candidate(&target, failed_at + retry_after * 3, retry_after)
                .is_some()
        );
    }

    #[test]
    fn presented_surface_clears_failures() {
        let target = target(&[display(4, Some("DP-1")), display(312, Some("DP-1"))]);
        let now = Instant::now();
        let mut failures = DisplayFailures::default();
        failures.record_failure(target.key(), DisplayId::new(312), now);
        failures.record_presented(target.key());

        let candidate = failures.candidate(&target, now, Duration::from_secs(5));

        assert_eq!(
            candidate.map(|candidate| candidate.id()),
            Some(DisplayId::new(312))
        );
    }
}
