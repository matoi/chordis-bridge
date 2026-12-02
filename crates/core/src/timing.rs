//! Keystroke timing trace formatting, JSONL export, and statistical aggregation.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use chordis_bridge_protocol::{
    format_trace_kana, TraceEvent, TRACE_3KEY_KEEP_12, TRACE_3KEY_PREFER_23, TRACE_CAT_COMBO,
    TRACE_CAT_HT, TRACE_CAT_THUMB,
    TRACE_COMBO_3RD_KEY, TRACE_COMBO_CHAIN_3KEY, TRACE_COMBO_CROSS_OK, TRACE_COMBO_DIRECT_3KEY,
    TRACE_COMBO_NESTED_RELEASE, TRACE_COMBO_ON_PRESS, TRACE_COMBO_THUMB,
    TRACE_COMBO_TIMEOUT_COMMIT, TRACE_GAP_EXCEEDED_MAX_GAP, TRACE_GAP_EXCEEDED_TIMEOUT,
    TRACE_HT_HOLD_GRACE_3RD_KEY, TRACE_HT_HOLD_GRACE_EXPIRED, TRACE_HT_HOLD_INTERRUPT,
    TRACE_HT_HOLD_TIMER, TRACE_HT_TAP_3KEY_COMBO, TRACE_HT_TAP_FORCE, TRACE_HT_TAP_GRACE_RESCUED,
    TRACE_HT_TAP_OWN_RELEASE, TRACE_HT_TAP_POSITIONAL, TRACE_HT_TAP_PRIOR_IDLE,
    TRACE_HT_TAP_QUICK_TAP, TRACE_KIND_COMBO_3KEY_CMP, TRACE_KIND_COMBO_COMMIT,
    TRACE_KIND_COMBO_GAP_REJECT, TRACE_KIND_COMBO_ROLLOVER, TRACE_KIND_COMBO_TIMEOUT,
    TRACE_KIND_HT_RESOLVE, TRACE_KIND_THUMB_3KEY_CMP, TRACE_KIND_THUMB_POSTFIX,
    TRACE_KIND_THUMB_SEQ_CHECK, TRACE_MS_NA, TRACE_POS_NA, TRACE_POSTFIX_CHAR_D1,
    TRACE_POSTFIX_MISS_TIMEOUT, TRACE_POSTFIX_OTHER_THUMB, TRACE_POSTFIX_THUMB_UP,
    TRACE_POSTFIX_TIMEOUT, TRACE_ROLLOVER_CHAIN_ONLY, TRACE_ROLLOVER_MIN_OVERLAP,
    TRACE_ROLLOVER_RATIO, TRACE_SEQ_MIN_OVERLAP, TRACE_SEQ_RATIO, TRACE_SEQ_SIMULTANEOUS,
    TRACE_SEQ_SLOW_PREFIX, TRACE_THUMB_CMP_FIRST, TRACE_THUMB_CMP_SECOND,
};

/// Parse a comma-separated `--trace-only` filter string into a `TRACE_CAT_*` bitmask.
pub fn parse_trace_categories(spec: &str) -> Result<u8, String> {
    let mut mask = 0u8;
    for raw in spec.split(',') {
        let token = raw.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        match token.as_str() {
            "combo" | "combos" => mask |= TRACE_CAT_COMBO,
            "thumb" | "thumbs" | "shift" => mask |= TRACE_CAT_THUMB,
            "ht" | "hold-tap" | "holdtap" => mask |= TRACE_CAT_HT,
            "all" => mask |= TRACE_CAT_COMBO | TRACE_CAT_THUMB | TRACE_CAT_HT,
            other => {
                return Err(format!(
                    "unknown trace category '{other}' (expected combo, thumb, ht, or all)"
                ))
            }
        }
    }
    if mask == 0 {
        return Err("trace category filter must not be empty".to_string());
    }
    Ok(mask)
}

pub fn kind_name(kind: u8) -> &'static str {
    match kind {
        TRACE_KIND_COMBO_COMMIT => "COMBO_COMMIT",
        TRACE_KIND_COMBO_ROLLOVER => "COMBO_ROLLOVER",
        TRACE_KIND_COMBO_GAP_REJECT => "COMBO_GAP_REJECT",
        TRACE_KIND_COMBO_3KEY_CMP => "COMBO_3KEY_CMP",
        TRACE_KIND_COMBO_TIMEOUT => "COMBO_TIMEOUT",
        TRACE_KIND_THUMB_POSTFIX => "THUMB_POSTFIX",
        TRACE_KIND_THUMB_SEQ_CHECK => "THUMB_SEQ_CHECK",
        TRACE_KIND_THUMB_3KEY_CMP => "THUMB_3KEY_CMP",
        TRACE_KIND_HT_RESOLVE => "HT_RESOLVE",
        _ => "UNKNOWN",
    }
}

pub fn outcome_name(ev: &TraceEvent) -> &'static str {
    let o = ev.outcome();
    match ev.kind {
        TRACE_KIND_COMBO_COMMIT => match o {
            TRACE_COMBO_ON_PRESS => "on-press",
            TRACE_COMBO_NESTED_RELEASE => "nested",
            TRACE_COMBO_CROSS_OK => "cross-ok",
            TRACE_COMBO_3RD_KEY => "3rd-key",
            TRACE_COMBO_CHAIN_3KEY => "chain-3k",
            TRACE_COMBO_DIRECT_3KEY => "direct-3k",
            TRACE_COMBO_THUMB => "thumb",
            TRACE_COMBO_TIMEOUT_COMMIT => "timeout",
            _ => "other",
        },
        TRACE_KIND_COMBO_ROLLOVER => match o {
            TRACE_ROLLOVER_MIN_OVERLAP => "min-overlap",
            TRACE_ROLLOVER_RATIO => "ratio",
            TRACE_ROLLOVER_CHAIN_ONLY => "chain-only",
            _ => "other",
        },
        TRACE_KIND_COMBO_GAP_REJECT => match o {
            TRACE_GAP_EXCEEDED_MAX_GAP => "max-gap",
            TRACE_GAP_EXCEEDED_TIMEOUT => "combo-timeout",
            _ => "other",
        },
        TRACE_KIND_COMBO_3KEY_CMP => match o {
            TRACE_3KEY_KEEP_12 => "keep-12",
            TRACE_3KEY_PREFER_23 => "prefer-23",
            _ => "other",
        },
        TRACE_KIND_COMBO_TIMEOUT => match o {
            0 => "still-held",
            1 => "released",
            _ => "other",
        },
        TRACE_KIND_THUMB_POSTFIX => match o {
            TRACE_POSTFIX_TIMEOUT => "timeout",
            TRACE_POSTFIX_THUMB_UP => "thumb-up",
            TRACE_POSTFIX_CHAR_D1 => "char-d1",
            TRACE_POSTFIX_OTHER_THUMB => "other-thumb",
            TRACE_POSTFIX_MISS_TIMEOUT => "miss>timeout",
            _ => "other",
        },
        TRACE_KIND_THUMB_SEQ_CHECK => match o {
            TRACE_SEQ_SIMULTANEOUS => "simul",
            TRACE_SEQ_MIN_OVERLAP => "seq(min-ov)",
            TRACE_SEQ_RATIO => "seq(ratio)",
            TRACE_SEQ_SLOW_PREFIX => "slow-prefix",
            _ => "other",
        },
        TRACE_KIND_THUMB_3KEY_CMP => match o {
            TRACE_THUMB_CMP_FIRST => "first(d1<=d2)",
            TRACE_THUMB_CMP_SECOND => "second(d1>d2)",
            _ => "other",
        },
        TRACE_KIND_HT_RESOLVE => match o {
            TRACE_HT_TAP_OWN_RELEASE => "TAP(release)",
            TRACE_HT_TAP_QUICK_TAP => "TAP(quick-tap)",
            TRACE_HT_TAP_PRIOR_IDLE => "TAP(prior-idle)",
            TRACE_HT_TAP_POSITIONAL => "TAP(positional)",
            TRACE_HT_TAP_GRACE_RESCUED => "TAP(grace)",
            TRACE_HT_TAP_3KEY_COMBO => "TAP(3key)",
            TRACE_HT_TAP_FORCE => "TAP(force)",
            TRACE_HT_HOLD_TIMER => "HOLD(timer)",
            TRACE_HT_HOLD_INTERRUPT => "HOLD(interrupt)",
            TRACE_HT_HOLD_GRACE_EXPIRED => "HOLD(grace-exp)",
            TRACE_HT_HOLD_GRACE_3RD_KEY => "HOLD(grace-3rd)",
            _ => "other",
        },
        _ => "unknown",
    }
}

fn format_pair_label(ev: &TraceEvent) -> String {
    if ev.anonymized() {
        return "[anon]".to_string();
    }
    let k1 = format_trace_kana(ev.kana1);
    let k2 = format_trace_kana(ev.kana2);
    let res = format_trace_kana(ev.result_kana);

    match ev.kind {
        TRACE_KIND_COMBO_COMMIT => {
            if matches!(
                ev.outcome(),
                TRACE_COMBO_CHAIN_3KEY | TRACE_COMBO_DIRECT_3KEY
            ) {
                let k3 = format_trace_kana(ev.aux);
                format!("[{k1}+{k2}+{k3}->{res}]")
            } else if ev.flag_bit0() {
                let sh = format_trace_kana(ev.aux);
                format!("[{sh}:{k1}+{k2}->{res}]")
            } else {
                format!("[{k1}+{k2}->{res}]")
            }
        }
        TRACE_KIND_COMBO_ROLLOVER | TRACE_KIND_COMBO_GAP_REJECT => {
            if ev.result_kana != 0xFF {
                format!("[{k1}+{k2}->{res}]")
            } else {
                format!("[{k1}+{k2}]")
            }
        }
        TRACE_KIND_COMBO_3KEY_CMP => format!("[{k1},{k2}->{res}]"),
        TRACE_KIND_COMBO_TIMEOUT => format!("[{k1}]"),
        TRACE_KIND_THUMB_POSTFIX | TRACE_KIND_THUMB_SEQ_CHECK | TRACE_KIND_THUMB_3KEY_CMP => {
            format!("[{k1}+{k2}->{res}]")
        }
        TRACE_KIND_HT_RESOLVE => {
            let p1 = if ev.pos1 != TRACE_POS_NA {
                format!("p{}", ev.pos1)
            } else {
                "-".to_string()
            };
            if ev.pos2 != TRACE_POS_NA {
                format!("[{k1}({p1}),p{}->{res}]", ev.pos2)
            } else {
                format!("[{k1}({p1})->{res}]")
            }
        }
        _ => format!("[{k1},{k2}->{res}]"),
    }
}

/// Format one `TraceEvent` as a concise real-time terminal line.
pub fn format_event_line(elapsed_ms: u64, device: &str, ev: &TraceEvent) -> String {
    let secs = elapsed_ms / 1000;
    let ms = elapsed_ms % 1000;
    let kind = kind_name(ev.kind);
    let out = outcome_name(ev);
    let pair = format_pair_label(ev);

    let detail = match ev.kind {
        TRACE_KIND_COMBO_COMMIT => {
            let mut s = format!("gap={}ms", ev.val1_ms);
            if let Some(v2) = ev.val2_opt() {
                if ev.outcome() == TRACE_COMBO_CROSS_OK {
                    let _ = write!(s, " ov={}ms", v2);
                } else {
                    let _ = write!(s, " d1={}ms", v2);
                }
            }
            if let Some(lim) = ev.limit_opt() {
                let _ = write!(s, " (lim={lim}ms, {out})");
            } else {
                let _ = write!(s, " ({out})");
            }
            s
        }
        TRACE_KIND_COMBO_ROLLOVER => {
            format!(
                "gap={}ms ov={}ms (min={}ms ratio={} -> {out})",
                ev.val1_ms, ev.val2_ms, ev.limit_ms, ev.aux
            )
        }
        TRACE_KIND_COMBO_GAP_REJECT => {
            let over = ev.val1_ms.saturating_sub(ev.limit_ms);
            format!(
                "gap={}ms (lim={}ms, +{over}ms {out})",
                ev.val1_ms, ev.limit_ms
            )
        }
        TRACE_KIND_COMBO_3KEY_CMP => {
            format!("d1={}ms d2={}ms -> {out}", ev.val1_ms, ev.val2_ms)
        }
        TRACE_KIND_COMBO_TIMEOUT => {
            format!("dur={}ms (lim={}ms, {out})", ev.val1_ms, ev.limit_ms)
        }
        TRACE_KIND_THUMB_POSTFIX => {
            if ev.outcome() == TRACE_POSTFIX_MISS_TIMEOUT {
                let over = ev.val1_ms.saturating_sub(ev.limit_ms);
                format!(
                    "gap={}ms (timeout={}ms, +{over}ms MISSED)",
                    ev.val1_ms, ev.limit_ms
                )
            } else {
                format!(
                    "gap={}ms (timeout={}ms, {out})",
                    ev.val1_ms, ev.limit_ms
                )
            }
        }
        TRACE_KIND_THUMB_SEQ_CHECK => {
            let dir = if ev.flag_bit0() { "prefix" } else { "postfix" };
            format!(
                "t1={}ms t2={}ms (min={}ms ratio={} {dir} -> {out})",
                ev.val1_ms, ev.val2_ms, ev.limit_ms, ev.aux
            )
        }
        TRACE_KIND_THUMB_3KEY_CMP => {
            let dir = if ev.flag_bit0() { "5.6" } else { "5.3" };
            format!(
                "d1={}ms d2={}ms (to={}ms {dir} -> {out})",
                ev.val1_ms, ev.val2_ms, ev.limit_ms
            )
        }
        TRACE_KIND_HT_RESOLVE => {
            let flavor = if ev.flag_bit0() { "tp" } else { "bal" };
            let mut s = format!("t={}ms", ev.val1_ms);
            if let Some(v2) = ev.val2_opt() {
                let _ = write!(s, " grace={}ms", v2);
            }
            let _ = write!(s, " (lim={}ms {flavor} -> {out})", ev.limit_ms);
            s
        }
        _ => format!(
            "v1={} v2={} lim={} ({out})",
            ev.val1_ms, ev.val2_ms, ev.limit_ms
        ),
    };

    let dev_prefix = if device.is_empty() {
        String::new()
    } else {
        format!("[{device}] ")
    };

    format!(
        "+{secs:02}.{ms:03}s {dev_prefix}L{} {kind:<16} {pair:<16} {detail}",
        ev.layer
    )
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Format one `TraceEvent` as a single JSON Lines record (zero external dependencies).
pub fn format_event_jsonl(elapsed_ms: u64, device: &str, ev: &TraceEvent) -> String {
    let v1 = if ev.val1_ms == TRACE_MS_NA {
        "null".to_string()
    } else {
        ev.val1_ms.to_string()
    };
    let v2 = if ev.val2_ms == TRACE_MS_NA {
        "null".to_string()
    } else {
        ev.val2_ms.to_string()
    };
    let lim = if ev.limit_ms == TRACE_MS_NA {
        "null".to_string()
    } else {
        ev.limit_ms.to_string()
    };
    let pos1 = if ev.pos1 == TRACE_POS_NA {
        "null".to_string()
    } else {
        ev.pos1.to_string()
    };
    let pos2 = if ev.pos2 == TRACE_POS_NA {
        "null".to_string()
    } else {
        ev.pos2.to_string()
    };
    format!(
        "{{\"elapsed_ms\":{elapsed_ms},\"device\":\"{}\",\"seq\":{},\"kind\":\"{}\",\
         \"outcome\":\"{}\",\"layer\":{},\"val1_ms\":{v1},\"val2_ms\":{v2},\
         \"limit_ms\":{lim},\"pos1\":{pos1},\"pos2\":{pos2},\
         \"kana1\":\"{}\",\"kana2\":\"{}\",\"result\":\"{}\",\"aux\":{},\"anon\":{}}}",
        json_escape(device),
        ev.seq,
        kind_name(ev.kind),
        outcome_name(ev),
        ev.layer,
        json_escape(&format_trace_kana(ev.kana1)),
        json_escape(&format_trace_kana(ev.kana2)),
        json_escape(&format_trace_kana(ev.result_kana)),
        ev.aux,
        ev.anonymized()
    )
}

#[derive(Debug, Default, Clone)]
struct SampleDist {
    values: Vec<u16>,
    last_limit: Option<u16>,
}

impl SampleDist {
    fn push(&mut self, val: u16, limit: Option<u16>) {
        if val != TRACE_MS_NA {
            self.values.push(val);
        }
        if let Some(lim) = limit {
            self.last_limit = Some(lim);
        }
    }

    fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn sorted(&self) -> Vec<u16> {
        let mut v = self.values.clone();
        v.sort_unstable();
        v
    }

    fn summary_line(&self, label: &str, metric: &str, limit_label: Option<&str>) -> String {
        let s = self.sorted();
        let n = s.len();
        let min = s[0];
        let p50 = percentile(&s, 50);
        let p90 = percentile(&s, 90);
        let p95 = percentile(&s, 95);
        let max = s[n - 1];
        let mut line = format!(
            "  {label:<28} n={n:<4} {metric} min={min}ms p50={p50}ms p90={p90}ms p95={p95}ms max={max}ms"
        );
        if let (Some(lbl), Some(lim)) = (limit_label, self.last_limit) {
            let _ = write!(line, " ({lbl}={lim}ms)");
        }
        line
    }
}

fn percentile(sorted: &[u16], pct: usize) -> u16 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) * pct + 50) / 100;
    sorted[idx.min(sorted.len() - 1)]
}

/// Session-wide timing trace statistical aggregator.
#[derive(Debug, Default, Clone)]
pub struct TimingStats {
    pub total_events: usize,
    pub dropped_events: usize,
    last_seq_by_device: BTreeMap<String, u8>,
    layers_seen: BTreeMap<u8, usize>,

    // Character combo
    combo_commit_gap: SampleDist,
    combo_cross_ok_ov: SampleDist,
    combo_gap_reject: SampleDist,
    combo_rollover_gap: SampleDist,
    combo_rollover_ov: SampleDist,
    combo_3key_keep12: usize,
    combo_3key_prefer23: usize,
    combo_timeout: SampleDist,

    // Thumb shift
    thumb_postfix_commit: SampleDist,
    thumb_postfix_miss: SampleDist,
    thumb_seq_simul_t2: SampleDist,
    thumb_seq_split_t2: SampleDist,
    thumb_seq_split_t1: SampleDist,
    thumb_3key_first: usize,
    thumb_3key_second: usize,

    // Built-in hold-tap
    ht_tap_release: SampleDist,
    ht_tap_quick: SampleDist,
    ht_tap_prior_idle: SampleDist,
    ht_tap_grace: SampleDist,
    ht_tap_other: usize,
    ht_hold_timer: SampleDist,
    ht_hold_interrupt: SampleDist,
    ht_hold_grace: SampleDist,
}

impl TimingStats {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ingest one decoded `TraceEvent` from `device_key`, updating sequence drop counters.
    pub fn record(&mut self, device_key: &str, ev: &TraceEvent) {
        self.total_events += 1;
        *self.layers_seen.entry(ev.layer).or_insert(0) += 1;

        if let Some(&prev_seq) = self.last_seq_by_device.get(device_key) {
            let delta = ev.seq.wrapping_sub(prev_seq);
            if delta > 1 {
                self.dropped_events += (delta - 1) as usize;
            }
        }
        self.last_seq_by_device.insert(device_key.to_string(), ev.seq);

        match ev.kind {
            TRACE_KIND_COMBO_COMMIT => {
                self.combo_commit_gap.push(ev.val1_ms, ev.limit_opt());
                if ev.outcome() == TRACE_COMBO_CROSS_OK {
                    self.combo_cross_ok_ov.push(ev.val2_ms, None);
                }
            }
            TRACE_KIND_COMBO_GAP_REJECT => {
                self.combo_gap_reject.push(ev.val1_ms, ev.limit_opt());
            }
            TRACE_KIND_COMBO_ROLLOVER => {
                self.combo_rollover_gap.push(ev.val1_ms, None);
                self.combo_rollover_ov.push(ev.val2_ms, ev.limit_opt());
            }
            TRACE_KIND_COMBO_3KEY_CMP => {
                if ev.outcome() == TRACE_3KEY_PREFER_23 {
                    self.combo_3key_prefer23 += 1;
                } else {
                    self.combo_3key_keep12 += 1;
                }
            }
            TRACE_KIND_COMBO_TIMEOUT => {
                self.combo_timeout.push(ev.val1_ms, ev.limit_opt());
            }
            TRACE_KIND_THUMB_POSTFIX => {
                if ev.outcome() == TRACE_POSTFIX_MISS_TIMEOUT {
                    self.thumb_postfix_miss.push(ev.val1_ms, ev.limit_opt());
                } else {
                    self.thumb_postfix_commit.push(ev.val1_ms, ev.limit_opt());
                }
            }
            TRACE_KIND_THUMB_SEQ_CHECK => match ev.outcome() {
                TRACE_SEQ_SIMULTANEOUS | TRACE_SEQ_SLOW_PREFIX => {
                    self.thumb_seq_simul_t2.push(ev.val2_ms, ev.limit_opt());
                }
                TRACE_SEQ_MIN_OVERLAP | TRACE_SEQ_RATIO => {
                    self.thumb_seq_split_t1.push(ev.val1_ms, None);
                    self.thumb_seq_split_t2.push(ev.val2_ms, ev.limit_opt());
                }
                _ => {}
            },
            TRACE_KIND_THUMB_3KEY_CMP => {
                if ev.outcome() == TRACE_THUMB_CMP_SECOND {
                    self.thumb_3key_second += 1;
                } else {
                    self.thumb_3key_first += 1;
                }
            }
            TRACE_KIND_HT_RESOLVE => match ev.outcome() {
                TRACE_HT_TAP_OWN_RELEASE => {
                    self.ht_tap_release.push(ev.val1_ms, ev.limit_opt());
                }
                TRACE_HT_TAP_QUICK_TAP => {
                    self.ht_tap_quick.push(ev.val1_ms, ev.limit_opt());
                }
                TRACE_HT_TAP_PRIOR_IDLE => {
                    self.ht_tap_prior_idle.push(ev.val1_ms, ev.limit_opt());
                }
                TRACE_HT_TAP_GRACE_RESCUED => {
                    self.ht_tap_grace.push(ev.val2_ms, ev.limit_opt());
                }
                TRACE_HT_TAP_POSITIONAL | TRACE_HT_TAP_3KEY_COMBO | TRACE_HT_TAP_FORCE => {
                    self.ht_tap_other += 1;
                }
                TRACE_HT_HOLD_TIMER => {
                    self.ht_hold_timer.push(ev.val1_ms, ev.limit_opt());
                }
                TRACE_HT_HOLD_INTERRUPT => {
                    self.ht_hold_interrupt.push(ev.val1_ms, ev.limit_opt());
                }
                TRACE_HT_HOLD_GRACE_EXPIRED | TRACE_HT_HOLD_GRACE_3RD_KEY => {
                    self.ht_hold_grace.push(ev.val2_ms, ev.limit_opt());
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Render a human-readable summary report with percentiles and tuning hints.
    pub fn render_summary(&self) -> String {
        let mut out = String::new();
        let layers: Vec<String> = self
            .layers_seen
            .iter()
            .map(|(l, c)| format!("L{l}({c})"))
            .collect();
        let layer_str = if layers.is_empty() {
            "-".to_string()
        } else {
            layers.join(", ")
        };

        let _ = writeln!(
            out,
            "\n=== Chordis Timing Summary ({} events, {} dropped, layers: {layer_str}) ===",
            self.total_events, self.dropped_events
        );

        if self.total_events == 0 {
            let _ = writeln!(out, "No timing trace events recorded.");
            return out;
        }

        // Character Combo section
        let has_combo = !self.combo_commit_gap.is_empty()
            || !self.combo_gap_reject.is_empty()
            || !self.combo_rollover_ov.is_empty()
            || !self.combo_timeout.is_empty()
            || self.combo_3key_keep12 > 0
            || self.combo_3key_prefer23 > 0;
        if has_combo {
            let _ = writeln!(out, "[Char Combo]");
            if !self.combo_commit_gap.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.combo_commit_gap
                        .summary_line("Commit", "gap", Some("lim"))
                );
            }
            if !self.combo_cross_ok_ov.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.combo_cross_ok_ov
                        .summary_line("Cross-release OK", "ov", None)
                );
            }
            if !self.combo_gap_reject.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.combo_gap_reject
                        .summary_line("Gap Rejected (missed)", "gap", Some("lim"))
                );
            }
            if !self.combo_rollover_ov.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.combo_rollover_ov
                        .summary_line("Cross Rollover -> SEQ", "ov", Some("min"))
                );
                let _ = writeln!(
                    out,
                    "{}",
                    self.combo_rollover_gap
                        .summary_line("Cross Rollover -> SEQ", "gap", None)
                );
            }
            if self.combo_3key_keep12 > 0 || self.combo_3key_prefer23 > 0 {
                let _ = writeln!(
                    out,
                    "  {:<28} keep-12={} prefer-23={}",
                    "3-Key Conflict (4.6)", self.combo_3key_keep12, self.combo_3key_prefer23
                );
            }
            if !self.combo_timeout.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.combo_timeout
                        .summary_line("Combo Timeout", "dur", Some("lim"))
                );
            }
        }

        // Thumb Shift section
        let has_thumb = !self.thumb_postfix_commit.is_empty()
            || !self.thumb_postfix_miss.is_empty()
            || !self.thumb_seq_simul_t2.is_empty()
            || !self.thumb_seq_split_t2.is_empty()
            || self.thumb_3key_first > 0
            || self.thumb_3key_second > 0;
        if has_thumb {
            let _ = writeln!(out, "[Thumb Shift]");
            if !self.thumb_postfix_commit.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.thumb_postfix_commit
                        .summary_line("Postfix Commit", "gap", Some("to"))
                );
            }
            if !self.thumb_postfix_miss.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.thumb_postfix_miss
                        .summary_line("Postfix Missed (>timeout)", "gap", Some("to"))
                );
            }
            if !self.thumb_seq_simul_t2.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.thumb_seq_simul_t2
                        .summary_line("Seq Check -> SIMUL", "t2", Some("min"))
                );
            }
            if !self.thumb_seq_split_t2.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.thumb_seq_split_t2
                        .summary_line("Seq Check -> SEQ", "t2", Some("min"))
                );
                let _ = writeln!(
                    out,
                    "{}",
                    self.thumb_seq_split_t1
                        .summary_line("Seq Check -> SEQ", "t1", None)
                );
            }
            if self.thumb_3key_first > 0 || self.thumb_3key_second > 0 {
                let _ = writeln!(
                    out,
                    "  {:<28} first(d1<=d2)={} second(d1>d2)={}",
                    "3-Key Partition (5.3/5.6)", self.thumb_3key_first, self.thumb_3key_second
                );
            }
        }

        // Built-in Hold-Tap section
        let has_ht = !self.ht_tap_release.is_empty()
            || !self.ht_tap_quick.is_empty()
            || !self.ht_tap_prior_idle.is_empty()
            || !self.ht_tap_grace.is_empty()
            || self.ht_tap_other > 0
            || !self.ht_hold_timer.is_empty()
            || !self.ht_hold_interrupt.is_empty()
            || !self.ht_hold_grace.is_empty();
        if has_ht {
            let _ = writeln!(out, "[Built-in Hold-Tap]");
            if !self.ht_tap_release.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_tap_release
                        .summary_line("TAP (own release)", "dur", Some("tt"))
                );
            }
            if !self.ht_tap_quick.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_tap_quick
                        .summary_line("TAP (quick-tap)", "gap", Some("qt"))
                );
            }
            if !self.ht_tap_prior_idle.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_tap_prior_idle
                        .summary_line("TAP (prior-idle)", "gap", Some("pi"))
                );
            }
            if !self.ht_tap_grace.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_tap_grace
                        .summary_line("TAP (grace rescued)", "gr", Some("lim"))
                );
            }
            if self.ht_tap_other > 0 {
                let _ = writeln!(
                    out,
                    "  {:<28} n={}",
                    "TAP (positional/3key/force)", self.ht_tap_other
                );
            }
            if !self.ht_hold_timer.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_hold_timer
                        .summary_line("HOLD (tapping-term)", "dur", Some("tt"))
                );
            }
            if !self.ht_hold_interrupt.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_hold_interrupt
                        .summary_line("HOLD (interrupt)", "dur", Some("tt"))
                );
            }
            if !self.ht_hold_grace.is_empty() {
                let _ = writeln!(
                    out,
                    "{}",
                    self.ht_hold_grace
                        .summary_line("HOLD (grace expired/3rd)", "gr", Some("lim"))
                );
            }
        }

        // Actionable tuning hints
        let mut hints = Vec::new();
        if !self.combo_gap_reject.is_empty() {
            let s = self.combo_gap_reject.sorted();
            let p50 = percentile(&s, 50);
            if let Some(lim) = self.combo_gap_reject.last_limit {
                if s[0] <= lim.saturating_add(25) {
                    hints.push(format!(
                        "combo-max-gap-ms: {} pair(s) missed just above {}ms (min={}ms, p50={}ms).",
                        s.len(),
                        lim,
                        s[0],
                        p50
                    ));
                }
            }
        }
        if !self.thumb_postfix_miss.is_empty() {
            let s = self.thumb_postfix_miss.sorted();
            if let Some(to) = self.thumb_postfix_miss.last_limit {
                if s[0] <= to.saturating_add(30) {
                    hints.push(format!(
                        "timeout-ms: {} postfix thumb(s) missed just past {}ms (min={}ms).",
                        s.len(),
                        to,
                        s[0]
                    ));
                }
            }
        }
        if !self.ht_tap_grace.is_empty() {
            let s = self.ht_tap_grace.sorted();
            let p95 = percentile(&s, 95);
            if let Some(lim) = self.ht_tap_grace.last_limit {
                if lim > 0 && p95.saturating_add(5) >= lim {
                    hints.push(format!(
                        "hold-after-partner-release-ms: grace rescues reach p95={}ms vs limit={}ms.",
                        p95, lim
                    ));
                }
            }
        }
        if !hints.is_empty() {
            let _ = writeln!(out, "[Tuning Notes]");
            for h in hints {
                let _ = writeln!(out, "  * {h}");
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chordis_bridge_protocol::{TRACE_KANA_SHIFT_BASE, VERSION};

    fn sample_ev(seq: u8, kind: u8, outcome_raw: u8, v1: u16, v2: u16, lim: u16) -> TraceEvent {
        TraceEvent {
            version: VERSION,
            seq,
            kind,
            outcome_raw,
            layer: 2,
            val1_ms: v1,
            val2_ms: v2,
            limit_ms: lim,
            pos1: 10,
            pos2: 11,
            kana1: 27, // ひ
            kana2: 37, // ゆ
            result_kana: 144, // ひゅ
            aux: 1,
        }
    }

    #[test]
    fn parse_categories_handles_variants() {
        assert_eq!(parse_trace_categories("combo").unwrap(), TRACE_CAT_COMBO);
        assert_eq!(
            parse_trace_categories("combo,thumb").unwrap(),
            TRACE_CAT_COMBO | TRACE_CAT_THUMB
        );
        assert_eq!(
            parse_trace_categories("ht").unwrap(),
            TRACE_CAT_HT
        );
        assert!(parse_trace_categories("invalid").is_err());
    }

    #[test]
    fn stats_tracks_drops_percentiles_and_hints() {
        let mut stats = TimingStats::new();
        stats.record(
            "dev1",
            &sample_ev(0, TRACE_KIND_COMBO_COMMIT, TRACE_COMBO_NESTED_RELEASE, 24, TRACE_MS_NA, 80),
        );
        // Skip seq 1, 2 -> 2 dropped packets
        stats.record(
            "dev1",
            &sample_ev(3, TRACE_KIND_COMBO_GAP_REJECT, TRACE_GAP_EXCEEDED_MAX_GAP, 88, TRACE_MS_NA, 80),
        );
        let mut thumb_ev = sample_ev(4, TRACE_KIND_THUMB_POSTFIX, TRACE_POSTFIX_MISS_TIMEOUT, 112, TRACE_MS_NA, 100);
        thumb_ev.kana1 = 6; // か
        thumb_ev.kana2 = TRACE_KANA_SHIFT_BASE;
        thumb_ev.result_kana = 47; // が
        stats.record("dev1", &thumb_ev);

        assert_eq!(stats.total_events, 3);
        assert_eq!(stats.dropped_events, 2);

        let line = format_event_line(1234, "LiNEA40", &thumb_ev);
        assert!(line.contains("+01.234s"));
        assert!(line.contains("か+S0(L)->が"));
        assert!(line.contains("MISSED"));

        let jsonl = format_event_jsonl(1234, "LiNEA40", &thumb_ev);
        assert!(jsonl.contains("\"kind\":\"THUMB_POSTFIX\""));
        assert!(jsonl.contains("\"val1_ms\":112"));

        let summary = stats.render_summary();
        assert!(summary.contains("3 events, 2 dropped"));
        assert!(summary.contains("[Char Combo]"));
        assert!(summary.contains("[Thumb Shift]"));
        assert!(summary.contains("combo-max-gap-ms"));
        assert!(summary.contains("timeout-ms"));
    }
}
