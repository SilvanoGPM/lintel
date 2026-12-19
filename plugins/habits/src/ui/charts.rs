//! Gráficos: anel, heatmap (estilo GitHub), barras, histograma e linha.

use super::gfx::{alpha, mix, r, white, Align, Color, Weight, R};
use super::widgets::{pct, Frame, DIM, EMPTY, FAINT, LINE, TEXT};
use crate::model::{Date, MONTHS_SHORT, WEEKDAYS_SHORT};

/// Anel de progresso com o texto no meio.
pub fn ring(f: &Frame, cx: f32, cy: f32, radius: f32, thick: f32, frac: f32, color: Color, label: &str, size: f32) {
    f.p.ring_stroke(cx, cy, radius, white(0.09), thick);
    f.p.arc(cx, cy, radius, frac, color, thick);
    if !label.is_empty() {
        f.p.text(label, r(cx - radius, cy - radius, radius * 2.0, radius * 2.0), size, Weight::Semibold, TEXT, Align::Center);
    }
}

/// Um dia do heatmap.
pub struct Cell {
    /// 0..1 (intensidade); `None` = sem nada agendado.
    pub value: Option<f32>,
    pub skipped: bool,
    pub tip: String,
}

/// Cor de uma intensidade: do apagado à cor cheia (como o GitHub, em 4 degraus + vazio).
pub fn shade(color: Color, v: f32) -> Color {
    if v <= 0.0 {
        return white(0.10);
    }
    let level = if v >= 1.0 {
        1.0
    } else if v >= 0.66 {
        0.72
    } else if v >= 0.33 {
        0.5
    } else {
        0.3
    };
    mix(alpha(color, 0.18), color, level)
}

/// Heatmap de `weeks` semanas terminando na semana de `end` (colunas = semanas, linhas =
/// segunda..domingo). `hit`: prefixo das áreas clicáveis por dia ("cell:<id>" → "cell:<id>:<data>").
/// Devolve a altura usada.
#[allow(clippy::too_many_arguments)]
pub fn heatmap(f: &mut Frame, x: f32, y: f32, end: Date, weeks: i32, cell: f32, gap: f32, color: Color, hit: Option<&str>, day: &dyn Fn(Date) -> Cell) -> f32 {
    let label_w = 30.0;
    let top = 18.0;
    let first = end.week_start().add(-7 * (weeks - 1));
    let step = cell + gap;
    // Meses no topo (onde começa cada um).
    let mut last_month = 0;
    for w in 0..weeks {
        let d = first.add(7 * w);
        let (_, m, day_of_month) = d.ymd();
        if m != last_month && day_of_month <= 7 {
            let mx = x + label_w + w as f32 * step;
            if w < weeks - 1 {
                f.p.text(MONTHS_SHORT[m as usize - 1], r(mx, y, 40.0, 14.0), 11.0, Weight::Regular, FAINT, Align::Left);
            }
            last_month = m;
        } else if last_month == 0 {
            last_month = m;
        }
    }
    for (i, label) in WEEKDAYS_SHORT.iter().enumerate() {
        if i % 2 == 0 {
            f.p.text(label, r(x, y + top + i as f32 * step - 2.0, label_w - 6.0, cell + 4.0), 10.5, Weight::Regular, FAINT, Align::Left);
        }
    }
    for w in 0..weeks {
        for dow in 0..7 {
            let d = first.add(7 * w + dow);
            if d > end {
                continue;
            }
            let rc = r(x + label_w + w as f32 * step, y + top + dow as f32 * step, cell, cell);
            let c = day(d);
            let fill = match c.value {
                None => EMPTY,
                Some(v) => shade(color, v),
            };
            f.p.fill(rc, 2.5, fill);
            if c.skipped {
                // Pulado: um traço no meio.
                f.p.line(rc.x + 3.0, rc.cy(), rc.right() - 3.0, rc.cy(), white(0.45), 1.4);
            }
            if d == end {
                f.p.stroke(rc.inset(-1.5, -1.5), 3.5, white(0.7), 1.2);
            }
            if let Some(prefix) = hit {
                f.hit(rc, format!("{prefix}:{}", d.iso()));
            }
            if !c.tip.is_empty() {
                f.tip(rc, c.tip);
            }
        }
    }
    top + 7.0 * step
}

/// Legenda "Menos ▢▢▢▢ Mais".
pub fn legend(f: &Frame, right: f32, y: f32, color: Color) {
    let cell = 10.0;
    let mut x = right - (5.0 * (cell + 3.0)) - 36.0;
    f.p.text("Menos", r(x - 40.0, y, 36.0, cell), 11.0, Weight::Regular, FAINT, Align::Right);
    for v in [0.0, 0.2, 0.5, 0.8, 1.0] {
        f.p.fill(r(x, y, cell, cell), 2.0, shade(color, v));
        x += cell + 3.0;
    }
    f.p.text("Mais", r(x + 2.0, y, 36.0, cell), 11.0, Weight::Regular, FAINT, Align::Left);
}

/// Barras verticais com rótulo embaixo e o valor em cima. `values`: (rótulo, valor 0..1).
pub fn bars(f: &mut Frame, rc: R, values: &[(String, Option<f32>)], color: &dyn Fn(f32) -> Color, show_values: bool) {
    let n = values.len().max(1) as f32;
    let label_h = 18.0;
    let value_h = if show_values { 16.0 } else { 0.0 };
    let plot = r(rc.x, rc.y + value_h, rc.w, rc.h - label_h - value_h);
    // Linhas de 50% e 100%.
    for t in [0.5f32, 1.0] {
        let y = plot.bottom() - plot.h * t;
        f.p.line(plot.x, y, plot.right(), y, LINE, 1.0);
    }
    let slot = plot.w / n;
    let bw = (slot * 0.56).min(34.0);
    for (i, (label, v)) in values.iter().enumerate() {
        let cx = plot.x + slot * (i as f32 + 0.5);
        let bar_bg = r(cx - bw / 2.0, plot.y, bw, plot.h);
        f.p.fill(bar_bg, 4.0, white(0.035));
        if let Some(v) = v {
            let h = (plot.h * v.clamp(0.0, 1.0)).max(3.0);
            f.p.fill(r(cx - bw / 2.0, plot.bottom() - h, bw, h), 4.0, color(*v));
            if show_values {
                f.p.text(&pct(*v), r(cx - slot / 2.0, plot.bottom() - h - value_h, slot, value_h - 2.0), 10.5, Weight::Regular, DIM, Align::Center);
            }
            f.tip(bar_bg, format!("{label}: {}", pct(*v)));
        } else {
            f.tip(bar_bg, format!("{label}: sem dados"));
        }
        f.p.text(label, r(cx - slot / 2.0, plot.bottom() + 3.0, slot, label_h - 3.0), 11.0, Weight::Regular, FAINT, Align::Center);
    }
}

/// Histograma de horas (0..23).
pub fn hours(f: &mut Frame, rc: R, counts: &[u32; 24], color: Color) {
    let max = counts.iter().copied().max().unwrap_or(0).max(1) as f32;
    let label_h = 18.0;
    let plot = r(rc.x, rc.y, rc.w, rc.h - label_h);
    f.p.line(plot.x, plot.bottom(), plot.right(), plot.bottom(), LINE, 1.0);
    let slot = plot.w / 24.0;
    let bw = (slot * 0.7).max(2.0);
    for (hour, &c) in counts.iter().enumerate() {
        let x = plot.x + slot * hour as f32 + (slot - bw) / 2.0;
        let col = r(x, plot.y, bw, plot.h);
        if c > 0 {
            let h = (plot.h * c as f32 / max).max(2.0);
            f.p.fill(r(x, plot.bottom() - h, bw, h), 2.0, mix(alpha(color, 0.45), color, c as f32 / max));
        }
        f.tip(col, format!("{hour:02}h: {c} {}", if c == 1 { "vez" } else { "vezes" }));
        if hour % 3 == 0 {
            f.p.text(&format!("{hour}h"), r(x - 10.0, plot.bottom() + 3.0, bw + 20.0, label_h - 3.0), 10.5, Weight::Regular, FAINT, Align::Center);
        }
    }
}

/// Linha 0..1 com área degradê, grade de 25 em 25% e rótulos de data.
pub fn line(f: &mut Frame, rc: R, values: &[(Date, f32)], color: Color) {
    if values.len() < 2 {
        return;
    }
    let label_h = 18.0;
    let axis_w = 34.0;
    let plot = r(rc.x + axis_w, rc.y + 4.0, rc.w - axis_w, rc.h - label_h - 4.0);
    for t in [0.0f32, 0.5, 1.0] {
        let y = plot.bottom() - plot.h * t;
        f.p.line(plot.x, y, plot.right(), y, LINE, 1.0);
        f.p.text(&pct(t), r(rc.x, y - 8.0, axis_w - 6.0, 16.0), 10.5, Weight::Regular, FAINT, Align::Right);
    }
    let n = values.len() as f32 - 1.0;
    let pts: Vec<(f32, f32)> = values.iter().enumerate().map(|(i, (_, v))| (plot.x + plot.w * i as f32 / n, plot.bottom() - plot.h * v.clamp(0.0, 1.0))).collect();
    f.p.area(&pts, plot.bottom(), alpha(color, 0.28));
    f.p.polyline(&pts, color, 2.2);
    if let Some(&(x, y)) = pts.last() {
        f.p.circle(x, y, 4.0, color);
        f.p.circle(x, y, 1.8, white(0.95));
    }
    // Datas: começo, meio e fim.
    for &i in &[0usize, values.len() / 2, values.len() - 1] {
        let (d, _) = values[i];
        let x = plot.x + plot.w * i as f32 / n;
        let align = if i == 0 { Align::Left } else if i == values.len() - 1 { Align::Right } else { Align::Center };
        let lx = match align {
            Align::Left => x,
            Align::Right => x - 80.0,
            Align::Center => x - 40.0,
        };
        f.p.text(&d.short(), r(lx, plot.bottom() + 3.0, 80.0, label_h - 3.0), 10.5, Weight::Regular, FAINT, align);
    }
    // Dica por trecho (a cada ~10 dias).
    let segs = 9usize.min(values.len() - 1);
    for k in 0..segs {
        let a = k * (values.len() - 1) / segs;
        let b = (k + 1) * (values.len() - 1) / segs;
        let x0 = plot.x + plot.w * a as f32 / n;
        let x1 = plot.x + plot.w * b as f32 / n;
        let (d, v) = values[b];
        f.tip(r(x0, plot.y, x1 - x0, plot.h), format!("{}: força {}", d.short(), pct(v)));
    }
}

/// Barra horizontal fina com fundo.
pub fn hbar(f: &Frame, rc: R, frac: f32, color: Color) {
    f.p.fill(rc, rc.h / 2.0, white(0.07));
    if frac > 0.0 {
        f.p.fill(r(rc.x, rc.y, (rc.w * frac.clamp(0.0, 1.0)).max(rc.h), rc.h), rc.h / 2.0, color);
    }
}
