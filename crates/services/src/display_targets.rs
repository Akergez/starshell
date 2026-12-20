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

pub fn display_target_for_output(cx: &App, output_name: &str) -> Option<DisplayTarget> {
    let key = output_display_key(output_name);
    display_targets(cx)
        .into_iter()
        .find(|target| target.key == key)
}

pub fn output_display_key(output_name: &str) -> DisplayKey {
    DisplayKey::Output(uuid_v5_dns(output_name))
}

fn uuid_v5_dns(name: &str) -> String {
    const NAMESPACE_DNS: [u8; 16] = [
        0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30,
        0xc8,
    ];
    let mut input = Vec::with_capacity(NAMESPACE_DNS.len() + name.len());
    input.extend_from_slice(&NAMESPACE_DNS);
    input.extend_from_slice(name.as_bytes());
    let digest = sha1(&input);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, value) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&value.to_be_bytes());
    }
    out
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

    #[test]
    fn output_display_key_matches_wayland_uuid_v5_dns() {
        assert_eq!(
            output_display_key("DP-1"),
            DisplayKey::Output("09e7b298-aad0-546d-a4de-adcb9106fd7d".to_string())
        );
        assert_eq!(
            output_display_key("HDMI-A-1"),
            DisplayKey::Output("56f01978-2d1e-5e26-bbe4-cc5fd992f8af".to_string())
        );
        assert_eq!(
            output_display_key("www.example.com"),
            DisplayKey::Output("2ed6657d-e927-568b-95e1-2665a8aea6a2".to_string())
        );
    }
}
