//! An opaque WebP of raw token counts from the report. Empty intervals are gaps.

use bosun_store::Reader;
use font8x8::legacy::BASIC_LEGACY;
use image_webp::{ColorType, EncodingError, WebPEncoder};

use super::{Command, Reply};
use crate::executor::blocking;

const MAX_POINTS: u16 = 24;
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
    match blocking(move || render(label, &points)).await {
        Ok(webp) => Reply::Chart {
            caption,
            webp: webp.into(),
        },
        Err(_) => Reply::Text(caption),
    }
}

fn render(label: &str, points: &[Option<u128>]) -> Result<Vec<u8>, EncodingError> {
    let mut pixels = vec![255; WIDTH as usize * HEIGHT as usize * 3];
    text(&mut pixels, LEFT, 20, &format!("Recorded usage ({label})"));
    text(
        &mut pixels,
        LEFT,
        50,
        "Tokens per interval. Gaps have no data.",
    );
    text(&mut pixels, LEFT, 264, "Oldest");
    text(&mut pixels, LEFT + PLOT_WIDTH - 6 * 16, 264, "Newest");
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
    let mut webp = Vec::new();
    WebPEncoder::new(&mut webp).encode(&pixels, WIDTH, HEIGHT, ColorType::Rgb8)?;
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

fn text(pixels: &mut [u8], x: usize, y: usize, label: &str) {
    const SCALE: usize = 2;
    for (index, byte) in label.bytes().enumerate() {
        let glyph = BASIC_LEGACY[usize::from(byte)];
        for (row, bits) in glyph.into_iter().enumerate() {
            for column in 0..8 {
                if bits & (1 << column) != 0 {
                    rectangle(
                        pixels,
                        x + (index * 8 + column) * SCALE,
                        y + row * SCALE,
                        SCALE,
                        SCALE,
                        INK,
                    );
                }
            }
        }
    }
}
