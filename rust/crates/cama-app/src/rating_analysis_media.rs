//! Native semantic PNG charts for `/ratinganalysis`.

use crate::drawing::{
    DISCORD_ACCENT, DISCORD_BG, DISCORD_DARKER, DISCORD_GREEN, DISCORD_GREY, DISCORD_GRID,
    DISCORD_WHITE, DISCORD_YELLOW, Rgba,
};
use crate::raster::{Raster, TextStyle};
use crate::rating_analysis_command::{CalibrationCurveData, RatingAnalysisDrawingPort};
use crate::rating_comparison_service::RatingComparisonResult;

// Matplotlib's production `draw_rating_comparison_chart` uses a tight
// bounding box around a 10x4-inch figure.  The resulting attachment geometry
// for the fixed comparison fixture is 989x413; keep the native renderer on
// that same Discord attachment contract.
pub const COMPARISON_WIDTH: usize = 989;
pub const COMPARISON_HEIGHT: usize = 413;
// Matplotlib's tight bounding box trims the live attachments to these
// dimensions for the fixed visual-equivalence inputs.
pub const CALIBRATION_WIDTH: usize = 640;
pub const CALIBRATION_HEIGHT: usize = 490;
pub const TREND_WIDTH: usize = 789;
pub const TREND_HEIGHT: usize = 390;

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeRatingAnalysisDrawing;

impl RatingAnalysisDrawingPort for NativeRatingAnalysisDrawing {
    fn rating_comparison_chart(
        &mut self,
        comparison: &RatingComparisonResult,
    ) -> Result<Vec<u8>, String> {
        Ok(draw_rating_comparison_chart(comparison))
    }

    fn calibration_curve_chart(
        &mut self,
        curves: &CalibrationCurveData,
    ) -> Result<Vec<u8>, String> {
        Ok(draw_calibration_curve(curves))
    }

    fn prediction_over_time_chart(
        &mut self,
        comparison: &RatingComparisonResult,
        window: usize,
    ) -> Result<Vec<u8>, String> {
        draw_prediction_over_time(comparison, window)
    }
}

#[must_use]
pub fn draw_rating_comparison_chart(comparison: &RatingComparisonResult) -> Vec<u8> {
    let mut canvas = Raster::new(COMPARISON_WIDTH, COMPARISON_HEIGHT, DISCORD_BG);
    canvas.text_centered(
        &format!(
            "RATING SYSTEM COMPARISON ({} MATCHES)",
            comparison.matches_analyzed
        ),
        18,
        DISCORD_WHITE,
        2,
    );
    let metrics = [
        (
            "BRIER SCORE",
            comparison.glicko.brier_score,
            comparison.openskill.brier_score,
            true,
        ),
        (
            "ACCURACY",
            comparison.glicko.accuracy,
            comparison.openskill.accuracy,
            false,
        ),
        (
            "LOG LOSS",
            comparison.glicko.log_loss,
            comparison.openskill.log_loss,
            true,
        ),
    ];
    for (index, (label, raw_glicko, raw_openskill, lower_is_better)) in
        metrics.into_iter().enumerate()
    {
        let both_finite = raw_glicko.is_finite() && raw_openskill.is_finite();
        let glicko = if raw_glicko.is_finite() {
            raw_glicko
        } else {
            0.0
        };
        let openskill = if raw_openskill.is_finite() {
            raw_openskill
        } else {
            0.0
        };
        // These match the three axes of the legacy Python chart after its
        // tight layout: 275x275 panels with 48px gaps.
        let left = 58 + i32::try_from(index).unwrap_or_default() * 323;
        let right = left + 275;
        let top = 104;
        let baseline = 379;
        canvas.fill_rect(left, top, right, baseline, DISCORD_DARKER);
        canvas.text_centered_in(label, left, right, 67, DISCORD_WHITE, 2);
        let subtitle = if lower_is_better {
            "(LOWER = BETTER)"
        } else {
            "(HIGHER = BETTER)"
        };
        canvas.text_centered_in(subtitle, left, right, 82, DISCORD_WHITE, 1);
        canvas.line((left, baseline), (right, baseline), DISCORD_GRID, 1);
        // Matplotlib's y-axis leaves only a small automatic headroom above
        // the tallest bar.  The fixed native plot uses the same 264px data
        // span and lets the maximum value reach that span.
        let maximum = glicko.max(openskill).max(0.001);
        let g_height = (264.0 * (glicko / maximum).clamp(0.0, 1.0)).round() as i32;
        let o_height = (264.0 * (openskill / maximum).clamp(0.0, 1.0)).round() as i32;
        canvas.fill_rect(
            left + 11,
            baseline - g_height,
            left + 124,
            baseline,
            DISCORD_ACCENT,
        );
        canvas.fill_rect(
            left + 151,
            baseline - o_height,
            left + 264,
            baseline,
            DISCORD_GREEN,
        );
        if both_finite && glicko != openskill {
            let glicko_wins = if lower_is_better {
                glicko < openskill
            } else {
                glicko > openskill
            };
            let winner = if glicko_wins {
                (left + 9, baseline - g_height - 2, left + 126, baseline + 2)
            } else {
                (
                    left + 149,
                    baseline - o_height - 2,
                    left + 266,
                    baseline + 2,
                )
            };
            canvas.outline_rect(winner.0, winner.1, winner.2, winner.3, DISCORD_YELLOW, 2);
        }
        canvas.text_centered_in("GLICKO-2", left + 11, left + 124, 389, DISCORD_GREY, 1);
        canvas.text_centered_in("OPENSKILL", left + 151, left + 264, 389, DISCORD_GREY, 1);
        canvas.text_centered_in(
            &format!("{glicko:.3}"),
            left + 11,
            left + 124,
            baseline - g_height - 17,
            DISCORD_WHITE,
            1,
        );
        canvas.text_centered_in(
            &format!("{openskill:.3}"),
            left + 151,
            left + 264,
            baseline - o_height - 17,
            DISCORD_WHITE,
            1,
        );
    }
    canvas.encode_png()
}

#[must_use]
pub fn draw_calibration_curve(curves: &CalibrationCurveData) -> Vec<u8> {
    let mut canvas = Raster::new(CALIBRATION_WIDTH, CALIBRATION_HEIGHT, DISCORD_BG);
    canvas.text_centered(
        "CALIBRATION CURVE: PREDICTED VS ACTUAL",
        16,
        DISCORD_WHITE,
        2,
    );
    let plot = Plot::new((65, 55, 620, 435), PlotBounds::unit());
    canvas.fill_rect(plot.left, plot.top, plot.right, plot.bottom, DISCORD_DARKER);
    draw_grid(&mut canvas, &plot, 5);
    for step in 0..20 {
        let first = f64::from(step) / 20.0;
        let second = f64::from(step + 1) / 20.0;
        if step % 2 == 0 {
            canvas.line(
                plot.point(first, first),
                plot.point(second, second),
                DISCORD_GREY,
                1,
            );
        }
    }
    draw_curve(&mut canvas, &plot, &curves.glicko, DISCORD_ACCENT, false);
    draw_curve(&mut canvas, &plot, &curves.openskill, DISCORD_GREEN, true);
    canvas.label(70, 455, "PREDICTED WIN PROBABILITY", DISCORD_GREY, 1);
    canvas.label(405, 455, "GLICKO", DISCORD_ACCENT, 1);
    canvas.label(505, 455, "OPENSKILL", DISCORD_GREEN, 1);
    canvas.encode_png()
}

pub fn draw_prediction_over_time(
    comparison: &RatingComparisonResult,
    window: usize,
) -> Result<Vec<u8>, String> {
    if window == 0 {
        return Err("Trend window must be at least 1 match".to_owned());
    }
    if comparison.match_data.len() < window {
        return Err(format!("Need at least {window} matches for trend analysis"));
    }
    let mut glicko = Vec::new();
    let mut openskill = Vec::new();
    for end in window..=comparison.match_data.len() {
        let rows = &comparison.match_data[end - window..end];
        glicko.push(rows.iter().filter(|row| row.glicko_correct).count() as f64 / window as f64);
        openskill
            .push(rows.iter().filter(|row| row.openskill_correct).count() as f64 / window as f64);
    }
    let mut canvas = Raster::new(TREND_WIDTH, TREND_HEIGHT, DISCORD_BG);
    canvas.text_centered("PREDICTION ACCURACY OVER TIME", 16, DISCORD_WHITE, 2);
    let plot = Plot::new(
        (65, 55, 770, 335),
        PlotBounds {
            x_min: 0.0,
            x_max: (glicko.len() - 1).max(1) as f64,
            y_min: 0.3,
            y_max: 0.9,
        },
    );
    canvas.fill_rect(plot.left, plot.top, plot.right, plot.bottom, DISCORD_DARKER);
    draw_grid(&mut canvas, &plot, 6);
    for index in 0..10 {
        if index % 2 == 0 {
            let x1 = plot.left + (plot.right - plot.left) * index / 10;
            let x2 = plot.left + (plot.right - plot.left) * (index + 1) / 10;
            canvas.line((x1, plot.y(0.5)), (x2, plot.y(0.5)), DISCORD_GREY, 1);
        }
    }
    draw_series(&mut canvas, &plot, &glicko, DISCORD_ACCENT);
    draw_series(&mut canvas, &plot, &openskill, DISCORD_GREEN);
    canvas.label(70, 355, "MATCH NUMBER", DISCORD_GREY, 1);
    canvas.label(490, 355, "GLICKO", DISCORD_ACCENT, 1);
    canvas.label(590, 355, "OPENSKILL", DISCORD_GREEN, 1);
    Ok(canvas.encode_png())
}

fn draw_curve(
    canvas: &mut Raster,
    plot: &Plot,
    points: &[crate::rating_analysis_command::CalibrationPoint],
    color: Rgba,
    squares: bool,
) {
    let finite_points = points
        .iter()
        .filter(|point| point.predicted.is_finite() && point.actual_rate.is_finite())
        .collect::<Vec<_>>();
    for pair in finite_points.windows(2) {
        canvas.line(
            plot.point(pair[0].predicted, pair[0].actual_rate),
            plot.point(pair[1].predicted, pair[1].actual_rate),
            color,
            2,
        );
    }
    for point in finite_points {
        let center = plot.point(point.predicted, point.actual_rate);
        let radius = (3.0 + (point.count as f64).sqrt()).min(10.0).round() as i32;
        if squares {
            canvas.fill_rect(
                center.0 - radius,
                center.1 - radius,
                center.0 + radius + 1,
                center.1 + radius + 1,
                color,
            );
        } else {
            canvas.circle(center, radius, color);
        }
    }
}

fn draw_series(canvas: &mut Raster, plot: &Plot, values: &[f64], color: Rgba) {
    for (index, pair) in values.windows(2).enumerate() {
        canvas.line(
            plot.point(index as f64, pair[0]),
            plot.point((index + 1) as f64, pair[1]),
            color,
            2,
        );
    }
    if values.len() == 1 {
        canvas.circle(plot.point(0.0, values[0]), 3, color);
    }
}

fn draw_grid(canvas: &mut Raster, plot: &Plot, divisions: i32) {
    for step in 0..=divisions {
        let x = plot.left + (plot.right - plot.left) * step / divisions;
        let y = plot.top + (plot.bottom - plot.top) * step / divisions;
        canvas.line((x, plot.top), (x, plot.bottom), DISCORD_GRID, 1);
        canvas.line((plot.left, y), (plot.right, y), DISCORD_GRID, 1);
    }
}

#[derive(Clone, Copy)]
struct Plot {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
}

#[derive(Clone, Copy)]
struct PlotBounds {
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
}

impl PlotBounds {
    const fn unit() -> Self {
        Self {
            x_min: 0.0,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 1.0,
        }
    }
}

impl Plot {
    const fn new((left, top, right, bottom): (i32, i32, i32, i32), bounds: PlotBounds) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
            x_min: bounds.x_min,
            x_max: bounds.x_max,
            y_min: bounds.y_min,
            y_max: bounds.y_max,
        }
    }

    fn point(&self, x: f64, y: f64) -> (i32, i32) {
        (self.x(x), self.y(y))
    }

    fn x(&self, value: f64) -> i32 {
        self.left
            + (((value - self.x_min) / (self.x_max - self.x_min)).clamp(0.0, 1.0)
                * f64::from(self.right - self.left)) as i32
    }

    fn y(&self, value: f64) -> i32 {
        self.bottom
            - (((value - self.y_min) / (self.y_max - self.y_min)).clamp(0.0, 1.0)
                * f64::from(self.bottom - self.top)) as i32
    }
}

impl Raster {
    fn label(&mut self, x: i32, y: i32, text: &str, color: Rgba, scale: i32) {
        self.styled_text(x, y, text, color, label_style(scale));
    }

    fn text_centered(&mut self, text: &str, y: i32, color: Rgba, scale: i32) {
        self.text_centered_in(text, 0, self.width as i32, y, color, scale);
    }

    fn text_centered_in(
        &mut self,
        text: &str,
        left: i32,
        right: i32,
        y: i32,
        color: Rgba,
        scale: i32,
    ) {
        let width = label_style(scale).width(text);
        self.label(left + (right - left - width) / 2, y, text, color, scale);
    }
}

fn label_style(scale: i32) -> TextStyle {
    if scale >= 2 {
        TextStyle::bold(18.0)
    } else {
        TextStyle::regular(10.0)
    }
}

#[cfg(test)]
mod tests;
