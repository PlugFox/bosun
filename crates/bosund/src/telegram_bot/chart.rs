//! An SVG of raw token counts from the report's typed usage rows. Empty intervals are gaps.

use std::fmt::Write as _;

use bosun_store::Reader;

use super::{Command, Reply};

const MAX_POINTS: u16 = 24;

#[derive(Clone, Copy)]
pub(super) enum Range {
    Hour,
    Day,
}

impl Range {
    const fn minutes(self) -> u16 {
        match self {
            Self::Hour => 60,
            Self::Day => 24 * 60,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Hour => "last hour",
            Self::Day => "last 24 hours",
        }
    }
}

pub(super) async fn answer(reader: &Reader, range: Range) -> Reply {
    let minutes = range.minutes();
    let span_ms = i64::from(minutes) * 60_000;
    let to_ms = crate::overview::now_ms().saturating_add(1);
    let from_ms = to_ms - span_ms;
    let Ok((_, rows)) = reader.usage(from_ms, to_ms).await else {
        return Reply::Text(Command::Chart(range).unavailable().to_owned());
    };
    let label = range.label();
    // Mutant (`mutant_night_tg_chart_missing_is_zero`): invent zero samples for an empty range.
    if rows.is_empty() && !bosun_mutant::mutant!("mutant_night_tg_chart_missing_is_zero") {
        return Reply::Text(format!("Usage unavailable ({label}): no recorded samples."));
    }
    // Mutant (`mutant_night_tg_chart_ignores_cap`): render a point for each minute.
    let count = if bosun_mutant::mutant!("mutant_night_tg_chart_ignores_cap") {
        minutes
    } else {
        minutes.min(MAX_POINTS)
    };
    let mut points = vec![None; usize::from(count)];
    if rows.is_empty() {
        points.fill(Some(0));
    }
    for row in &rows {
        let bucket = (row.ts_ms - from_ms) * i64::from(count) / span_ms;
        let bucket = usize::try_from(bucket).expect("usage row is inside the chart range");
        let t = row.tokens;
        let total = [
            t.input,
            t.output,
            t.cache_read,
            t.cache_write_5m,
            t.cache_write_1h,
        ]
        .into_iter()
        .map(u128::from)
        .sum::<u128>();
        *points[bucket].get_or_insert(0) += total;
    }
    let total = points.iter().flatten().sum::<u128>();
    let messages = rows.len();
    let unit = if messages == 1 { "message" } else { "messages" };
    let caption = format!(
        "Recorded usage ({label}): {messages} {unit}, {total} tokens. Local coverage may be incomplete."
    );
    Reply::Chart {
        caption,
        svg: render(label, &points),
    }
}

fn render(label: &'static str, points: &[Option<u128>]) -> String {
    const LEFT: usize = 24;
    const WIDTH: usize = 672;
    const BASELINE: u128 = 236;
    const HEIGHT: u128 = 156;

    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="720" height="288" viewBox="0 0 720 288">
<path d="M0 0H720V288H0Z" fill="white"/>
<g font-family="sans-serif" fill="#172b42">
<text x="24" y="34" font-size="21">Recorded usage ({label})</text>
<text x="24" y="60" font-size="14">Tokens per interval. Gaps have no recorded samples.</text>
<text x="24" y="262" font-size="13">Oldest</text>
<text x="696" y="262" font-size="13" text-anchor="end">Newest</text>
</g><path d="M24 {BASELINE}H696" stroke="#a1afbf"/><g fill="#1a6396">"##
    );
    let peak = points.iter().flatten().copied().max().unwrap_or(0).max(1);
    for (index, &point) in points.iter().enumerate() {
        let Some(value) = point else { continue };
        let x = LEFT + index * WIDTH / points.len();
        let end = LEFT + (index + 1) * WIDTH / points.len();
        let width = (end - x).saturating_sub(2).max(1);
        let height = (value * HEIGHT / peak).max(2);
        let y = BASELINE - height;
        let _ = write!(
            svg,
            r#"<rect x="{x}" y="{y}" width="{width}" height="{height}"><title>{value}</title></rect>"#
        );
    }
    svg.push_str("</g></svg>");
    svg
}
