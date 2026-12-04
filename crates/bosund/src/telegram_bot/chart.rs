//! Inline WebP charts over the dashboard's bounded delivery and usage aggregates.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use bosun_api::{DeliveryBucket, DeliverySample};
use bosun_core::Tokens;
use bosun_store::{Bill, Group, Reader};
use font8x8::legacy::BASIC_LEGACY;
use image_webp::{ColorType, EncodingError, WebPEncoder};

use super::Reply;
use crate::executor::blocking;
use crate::{api, delivery};

const DAY_MS: i64 = 86_400_000;
const WIDTH: u32 = 720;
const HEIGHT: u32 = 300;
const LEFT: usize = 24;
const PLOT_WIDTH: usize = 672;
const BASELINE: usize = 246;
const PLOT_HEIGHT: u128 = 152;
const INK: [u8; 3] = [23, 43, 66];
const BAR: [u8; 3] = [26, 99, 150];

#[derive(Clone, Copy)]
pub(super) enum Range {
    Hour,
    Day,
    Week,
}

impl Range {
    const fn minutes(self) -> u16 {
        match self {
            Self::Hour => 60,
            Self::Day => 24 * 60,
            Self::Week => 7 * 24 * 60,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Hour => "last hour",
            Self::Day => "last 24 hours",
            Self::Week => "last 7 days",
        }
    }
}

pub(super) async fn answer(reader: &Reader, range: Range, repo: Option<(&str, &str)>) -> Reply {
    let to_ms = crate::overview::now_ms().saturating_add(1);
    let from_ms = to_ms - i64::from(range.minutes()) * 60_000;
    if matches!(range, Range::Week) {
        return delivery_answer(reader, repo, from_ms, to_ms).await;
    }

    // Mutant (`mutant_night_tg_chart_ignores_cap`): render a point for each minute.
    let bins = if bosun_mutant::mutant!("mutant_night_tg_chart_ignores_cap") {
        (0..i64::from(range.minutes()))
            .map(|minute| from_ms + minute * 60_000..from_ms + (minute + 1) * 60_000)
            .collect()
    } else {
        api::chart_bins(from_ms, to_ms)
    };
    let Ok((_, groups, bills)) = reader
        .scoped_model_bills(from_ms..to_ms, repo.map(|(_, key)| key), None, &bins)
        .await
    else {
        return Reply::Text("Usage unavailable.".to_owned());
    };
    let label = range.label();
    let messages: u64 = bills.iter().map(|bill| bill.messages).sum();
    // Mutant (`mutant_night_tg_chart_missing_is_zero`): invent zero samples for an empty range.
    if messages == 0 && !bosun_mutant::mutant!("mutant_night_tg_chart_missing_is_zero") {
        return Reply::Text(format!("Usage unavailable ({label}): no recorded samples."));
    }
    let points: Vec<_> = bills
        .into_iter()
        .map(|bill| (bill.messages > 0 || messages == 0).then(|| raw_tokens(bill.tokens)))
        .collect();
    let total = points.iter().flatten().sum::<u128>();
    let unit = if messages == 1 { "message" } else { "messages" };
    let scope = scope_label(repo);
    let mut caption =
        format!("Recorded usage ({label}{scope}): {messages} {unit}, {total} raw tokens.");
    append_provider_usage(&mut caption, groups);
    chart_reply(caption, move || render_usage(label, &points)).await
}

pub(super) async fn delivery_answer(
    reader: &Reader,
    repo: Option<(&str, &str)>,
    from_ms: i64,
    to_ms: i64,
) -> Reply {
    let repo_key = repo.map(|(_, key)| key);
    // Mutant (`mutant_follow_tg_chart_mixes_repos`): count completions outside the selected repository.
    let completion_repo = if bosun_mutant::mutant!("mutant_follow_tg_chart_mixes_repos") {
        None
    } else {
        repo_key
    };
    let scope = bosun_heat::Scope {
        from_ms,
        to_ms,
        repo: completion_repo,
    };
    if !api::valid_chart_range(from_ms, to_ms) {
        return Reply::Text("Delivery unavailable.".to_owned());
    }
    let Ok(data) = delivery::read(reader, scope).await else {
        return Reply::Text("Delivery unavailable.".to_owned());
    };
    let total = data.summary(from_ms..to_ms);
    let bins = delivery::buckets(&data, scope);
    let scope = scope_label(repo);
    let mut caption = format!("Delivery (last 7 days{scope})");
    if total.completed == 0 {
        caption.push_str(": no successful completions.");
    } else {
        let _ = write!(
            caption,
            ": {} completed, {} retried.\nMedian phase times (ms): queue {}, agent {}, checks {}.",
            total.completed,
            total.retried,
            phase(&total.queue_ms, |value| value.to_string()),
            phase(&total.agent_ms, |value| value.to_string()),
            phase(&total.checks_ms, |value| value.to_string()),
        );
    }
    match reader
        .scoped_model_bills(from_ms..to_ms, repo_key, None, &[])
        .await
    {
        Ok((_, groups, _)) => append_provider_usage(&mut caption, groups),
        Err(_) => caption.push_str("\nProvider usage unavailable."),
    }
    if total.completed == 0 {
        Reply::Text(caption)
    } else {
        chart_reply(caption, move || render_delivery(&bins)).await
    }
}

fn scope_label(repo: Option<(&str, &str)>) -> String {
    repo.map_or_else(String::new, |(name, _)| {
        let mut chars = name.chars();
        let label: String = chars.by_ref().take(40).collect();
        let suffix = if chars.next().is_some() { "..." } else { "" };
        format!(", {label}{suffix}")
    })
}

fn raw_tokens(t: Tokens) -> u128 {
    [
        t.input,
        t.output,
        t.cache_read,
        t.cache_write_5m,
        t.cache_write_1h,
    ]
    .into_iter()
    .map(u128::from)
    .sum()
}

fn append_provider_usage(caption: &mut String, groups: BTreeMap<Group, Bill>) {
    let mut totals = BTreeMap::<&str, u128>::new();
    for (group, bill) in groups {
        if let Group::ProviderModel { provider, .. } = group {
            let label = match provider.as_str() {
                "claude" => "Claude",
                "codex" => "Codex",
                "agy" => "Agy",
                _ => "Other",
            };
            *totals.entry(label).or_default() += raw_tokens(bill.tokens);
        }
    }
    if totals.is_empty() {
        caption.push_str("\nProvider usage unavailable.");
        return;
    }
    let mut separator = "\nRecorded raw tokens by provider: ";
    for (label, tokens) in totals {
        let _ = write!(caption, "{separator}{label} {tokens}");
        separator = ", ";
    }
    caption.push_str(". Local coverage may be incomplete.");
}

pub(super) async fn chart_reply(
    caption: String,
    render: impl FnOnce() -> Result<Vec<u8>, EncodingError> + Send + 'static,
) -> Reply {
    match blocking(render).await {
        Ok(webp) => Reply::Chart {
            caption,
            webp: webp.into(),
        },
        Err(_) => Reply::Text(caption),
    }
}

fn render_usage(label: &str, points: &[Option<u128>]) -> Result<Vec<u8>, EncodingError> {
    let mut pixels = vec![255; WIDTH as usize * HEIGHT as usize * 3];
    text(
        &mut pixels,
        LEFT,
        20,
        2,
        &format!("Recorded usage ({label})"),
    );
    text(
        &mut pixels,
        LEFT,
        50,
        2,
        "Raw tokens per UTC hour. Gaps lack data.",
    );
    text(&mut pixels, LEFT, 264, 2, "Oldest");
    text(&mut pixels, LEFT + PLOT_WIDTH - 6 * 16, 264, 2, "Newest");
    rectangle(&mut pixels, LEFT, BASELINE, PLOT_WIDTH, 2, [161, 175, 191]);
    let peak = points.iter().flatten().copied().max().unwrap_or(0).max(1);
    for (index, &point) in points.iter().enumerate() {
        let Some(value) = point else { continue };
        let x = LEFT + index * PLOT_WIDTH / points.len();
        let end = LEFT + (index + 1) * PLOT_WIDTH / points.len();
        let width = (end - x).saturating_sub(2).max(1);
        let height = usize::try_from((value * PLOT_HEIGHT / peak).max(2))
            .expect("bar height fits inside the chart");
        rectangle(&mut pixels, x, BASELINE - height, width, height, BAR);
    }
    encode(&pixels)
}

fn phase(sample: &DeliverySample, format: impl FnOnce(u64) -> String) -> String {
    // Mutant (`mutant_follow_tg_chart_zeroes_missing`): present an unknown phase as zero.
    let value = if bosun_mutant::mutant!("mutant_follow_tg_chart_zeroes_missing") {
        Some(sample.median.unwrap_or(0))
    } else {
        sample.median
    };
    value.map_or_else(|| "unknown".to_owned(), format)
}

pub(super) fn render_delivery(bins: &[DeliveryBucket]) -> Result<Vec<u8>, EncodingError> {
    const GRID_LEFT: usize = 128;
    const GRID_END: usize = 696;
    const GRID_BASE: usize = 168;
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const ROWS: [&str; 5] = [
        "Completed",
        "Retried",
        "Queue (ms)",
        "Agent (ms)",
        "Checks (ms)",
    ];
    let mut pixels = vec![255; WIDTH as usize * HEIGHT as usize * 3];
    text(&mut pixels, LEFT, 20, 2, "Delivery (last 7 days)");
    text(
        &mut pixels,
        LEFT,
        52,
        1,
        "Completed cards per UTC day (* partial). Median phase times in milliseconds.",
    );
    rectangle(
        &mut pixels,
        GRID_LEFT,
        GRID_BASE,
        GRID_END - GRID_LEFT,
        2,
        [161, 175, 191],
    );
    for (index, label) in ROWS.into_iter().enumerate() {
        text(&mut pixels, LEFT, 197 + index * 18, 1, label);
    }
    let peak = bins
        .iter()
        .map(|bin| bin.delivery.completed)
        .max()
        .unwrap_or(0)
        .max(1);
    let width = (GRID_END - GRID_LEFT) / bins.len();
    for (index, bin) in bins.iter().enumerate() {
        let data = &bin.delivery;
        let center = GRID_LEFT + width * index + width / 2;
        if data.completed > 0 {
            let height = (data.completed.saturating_mul(86) / peak).max(2);
            rectangle(
                &mut pixels,
                center - 16,
                GRID_BASE - height,
                32,
                height,
                BAR,
            );
        }
        let day = bin.from_ms.div_euclid(DAY_MS).rem_euclid(7);
        let partial = if bin.to_ms - bin.from_ms < DAY_MS {
            "*"
        } else {
            ""
        };
        let day_label = format!(
            "{}{partial}",
            DAYS[usize::try_from(day).expect("day of week")]
        );
        text(
            &mut pixels,
            center - day_label.len() * 4,
            178,
            1,
            &day_label,
        );
        let values = [
            compact(data.completed as u64),
            compact(data.retried as u64),
            phase(&data.queue_ms, compact),
            phase(&data.agent_ms, compact),
            phase(&data.checks_ms, compact),
        ];
        for (row, value) in values.iter().enumerate() {
            text(
                &mut pixels,
                center - value.len() * 4,
                197 + row * 18,
                1,
                value,
            );
        }
    }
    encode(&pixels)
}

fn compact(value: u64) -> String {
    if value < 100_000_000 {
        value.to_string()
    } else {
        format!("{value:.1e}")
    }
}

pub(super) fn render_delivery_report(
    window: &str,
    first_pass: Option<usize>,
    completed: usize,
    cost_coverage: Option<usize>,
) -> Result<Vec<u8>, EncodingError> {
    let mut pixels = vec![255; WIDTH as usize * HEIGHT as usize * 3];
    text(
        &mut pixels,
        LEFT,
        20,
        2,
        &format!("Delivery report ({window})"),
    );
    text(
        &mut pixels,
        LEFT,
        62,
        2,
        &format!("Verified Done: {completed}"),
    );
    for (y, label, value) in [
        (114, "First-pass", first_pass),
        (200, "Sampled cost coverage", cost_coverage),
    ] {
        let value_label = value.map_or_else(|| "unavailable".to_owned(), |n| format!("{n}%"));
        text(&mut pixels, LEFT, y, 2, &format!("{label}: {value_label}"));
        if let Some(value) = value {
            rectangle(&mut pixels, LEFT, y + 28, PLOT_WIDTH, 24, [227, 234, 241]);
            rectangle(
                &mut pixels,
                LEFT,
                y + 28,
                PLOT_WIDTH * value.min(100) / 100,
                24,
                BAR,
            );
        }
    }
    encode(&pixels)
}

fn encode(pixels: &[u8]) -> Result<Vec<u8>, EncodingError> {
    let mut webp = Vec::new();
    WebPEncoder::new(&mut webp).encode(pixels, WIDTH, HEIGHT, ColorType::Rgb8)?;
    Ok(webp)
}

fn rectangle(pixels: &mut [u8], x: usize, y: usize, width: usize, height: usize, color: [u8; 3]) {
    for row in y..y + height {
        let start = (row * WIDTH as usize + x) * 3;
        pixels[start..start + width * 3]
            .as_chunks_mut::<3>()
            .0
            .fill(color);
    }
}

fn text(pixels: &mut [u8], x: usize, y: usize, scale: usize, label: &str) {
    for (index, byte) in label.bytes().enumerate() {
        let glyph = BASIC_LEGACY[usize::from(byte)];
        for (row, bits) in glyph.into_iter().enumerate() {
            for column in 0..8 {
                if bits & (1 << column) != 0 {
                    rectangle(
                        pixels,
                        x + (index * 8 + column) * scale,
                        y + row * scale,
                        scale,
                        scale,
                        INK,
                    );
                }
            }
        }
    }
}
