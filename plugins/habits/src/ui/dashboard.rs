//! Painel: barra lateral (visão geral, hoje, seus hábitos) e as páginas.

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE};

use super::charts::{self, Cell};
use super::detail;
use super::editor::Editor;
use super::gfx::{alpha, hex, r, white, Align, Weight, R};
use super::today::badge;
use super::widgets::{pct, rate_color, Btn, Frame, DIM, FAINT, GREEN, TEXT};
use super::{Cx, Kind, Screen, View};
use crate::model::{Date, Habit, Mark};
use crate::stats::{self, Day};
use crate::Env;

pub const SIDEBAR_W: f32 = 250.0;
pub const MARGIN: f32 = 32.0;

pub enum Page {
    Overview,
    Habit(String),
    Editor(Box<Editor>),
}

pub struct Dashboard {
    page: Page,
    /// Página antes do editor (para "Cancelar").
    back: Option<String>,
    scroll: f32,
    max_scroll: f32,
    show_archived: bool,
}

impl Dashboard {
    pub fn new(screen: Screen, env: &Env) -> Dashboard {
        let mut d = Dashboard { page: Page::Overview, back: None, scroll: 0.0, max_scroll: 0.0, show_archived: false };
        d.show(screen, env);
        d
    }

    fn go(&mut self, page: Page) {
        self.page = page;
        self.scroll = 0.0;
    }

    fn current_habit(&self) -> Option<String> {
        match &self.page {
            Page::Habit(id) => Some(id.clone()),
            _ => None,
        }
    }

    fn paint_sidebar(&self, f: &mut Frame, env: &Env, h: f32) {
        f.p.fill(r(0.0, 0.0, SIDEBAR_W, h), 0.0, super::gfx::rgba(0, 0, 0, 0.16));
        f.p.line(SIDEBAR_W, 0.0, SIDEBAR_W, h, white(0.06), 1.0);
        // Marca.
        let lr = r(20.0, 20.0, 30.0, 30.0);
        f.p.fill(lr, 8.0, GREEN);
        f.p.icon("E73E", lr.cx(), lr.cy(), 14.0, super::gfx::rgba(0, 0, 0, 0.85));
        f.p.text("Hábitos", r(60.0, 20.0, 160.0, 30.0), 18.0, Weight::Semibold, TEXT, Align::Left);

        let mut y = 72.0;
        let overview = matches!(self.page, Page::Overview);
        nav_item(f, y, "E9D2", "Visão geral", overview, "nav:overview");
        y += 38.0;
        nav_item(f, y, "E8BF", "Hoje", false, "nav:today");
        y += 50.0;
        f.p.text("SEUS HÁBITOS", r(24.0, y, 200.0, 16.0), 11.0, Weight::Semibold, FAINT, Align::Left);
        y += 24.0;

        let (_, today) = env.now();
        let store = env.store();
        let current = self.current_habit();
        let editing = match &self.page {
            Page::Editor(e) => e.id().map(String::from),
            _ => None,
        };
        for hb in store.habits.iter().filter(|h| !h.archived) {
            let id = format!("nav:habit:{}", hb.id);
            let selected = current.as_deref() == Some(&hb.id) || editing.as_deref() == Some(&hb.id);
            let rc = r(12.0, y, SIDEBAR_W - 24.0, 36.0);
            if selected {
                f.p.fill(rc, 6.0, white(0.09));
                f.p.fill(r(rc.x, rc.y + 10.0, 3.0, 16.0), 1.5, f.accent);
            } else if f.is_hover(&id) {
                f.p.fill(rc, 6.0, white(0.05));
            }
            badge(f, hb, rc.x + 22.0, rc.cy(), 12.0);
            let s = stats::habit_stats(hb, &store.log, today);
            let streak = if s.streak > 0 { format!("{}🔥", s.streak) } else { String::new() };
            let sw = f.p.measure(&streak, 12.0, Weight::Regular);
            f.p.text(&hb.name, r(rc.x + 42.0, rc.y, rc.w - 52.0 - sw, rc.h), 13.0, Weight::Regular, TEXT, Align::Left);
            f.p.text(&streak, r(rc.right() - sw - 10.0, rc.y, sw + 4.0, rc.h), 12.0, Weight::Regular, DIM, Align::Left);
            f.hit(rc, id);
            y += 38.0;
        }
        y += 6.0;
        f.button(r(16.0, y, SIDEBAR_W - 32.0, 32.0), "Novo hábito", Some("E710"), Btn::Subtle, "nav:new");
        y += 44.0;
        let archived: Vec<&Habit> = store.habits.iter().filter(|h| h.archived).collect();
        if !archived.is_empty() {
            let label = format!("{} Arquivados ({})", if self.show_archived { "▾" } else { "▸" }, archived.len());
            let rc = r(12.0, y, SIDEBAR_W - 24.0, 28.0);
            if f.is_hover("nav:archived") {
                f.p.fill(rc, 6.0, white(0.05));
            }
            f.p.text(&label, r(24.0, y, 200.0, 28.0), 12.0, Weight::Regular, DIM, Align::Left);
            f.hit(rc, "nav:archived");
            y += 30.0;
            if self.show_archived {
                for hb in archived {
                    let id = format!("nav:habit:{}", hb.id);
                    let rc = r(12.0, y, SIDEBAR_W - 24.0, 32.0);
                    if current.as_deref() == Some(&hb.id) {
                        f.p.fill(rc, 6.0, white(0.09));
                    } else if f.is_hover(&id) {
                        f.p.fill(rc, 6.0, white(0.05));
                    }
                    badge(f, hb, rc.x + 22.0, rc.cy(), 11.0);
                    f.p.text(&hb.name, r(rc.x + 42.0, rc.y, rc.w - 50.0, rc.h), 12.5, Weight::Regular, DIM, Align::Left);
                    f.hit(rc, id);
                    y += 34.0;
                }
            }
        }
    }

    fn paint_overview(&self, f: &mut Frame, env: &Env, x: f32, y0: f32, cw: f32) -> f32 {
        let (_, today) = env.now();
        let store = env.store();
        let habits: Vec<&Habit> = store.active().collect();
        let mut y = y0;
        let (_, m, d) = today.ymd();
        f.p.text("Visão geral", r(x, y, cw, 34.0), 26.0, Weight::Semibold, TEXT, Align::Left);
        f.p.text(&format!("{d} de {} de {}", crate::model::MONTHS_LONG[m as usize - 1], today.ymd().0), r(x, y + 36.0, cw, 18.0), 13.0, Weight::Regular, DIM, Align::Left);
        y += 70.0;
        if habits.is_empty() {
            let rc = r(x, y, cw, 150.0);
            f.card(rc);
            f.p.text("Comece criando um hábito", r(x + 24.0, y + 24.0, cw - 48.0, 24.0), 16.0, Weight::Semibold, TEXT, Align::Left);
            f.p.text_wrap(
                "Escolha os dias da semana, a meta por dia e os horários dos lembretes. A ilha avisa na hora, e este painel mostra o que você está seguindo e o que está falhando.",
                r(x + 24.0, y + 54.0, cw - 48.0, 44.0),
                13.0,
                Weight::Regular,
                DIM,
            );
            f.button(r(x + 24.0, y + 102.0, 150.0, 32.0), "Novo hábito", Some("E710"), Btn::Accent, "nav:new");
            return y + 150.0 - y0;
        }

        // --- Cartões.
        let gap = 12.0;
        let kw = (cw - 3.0 * gap) / 4.0;
        let kh = 100.0;
        let of_day = store.of_day(today);
        let done = of_day.iter().filter(|h| store.count(today, &h.id) >= h.target.max(1)).count();
        let settled = of_day.iter().filter(|h| store.settled(today, h)).count();
        let c0 = r(x, y, kw, kh);
        f.card(c0);
        let frac = if of_day.is_empty() { 0.0 } else { done as f32 / of_day.len() as f32 };
        charts::ring(f, c0.x + 46.0, c0.cy(), 28.0, 5.0, frac, GREEN, &format!("{done}/{}", of_day.len()), 13.0);
        f.p.text("Hoje", r(c0.x + 88.0, c0.y + 24.0, kw - 96.0, 18.0), 12.5, Weight::Regular, DIM, Align::Left);
        let today_line = if of_day.is_empty() {
            "nada agendado".to_string()
        } else if settled == of_day.len() {
            "tudo resolvido".to_string()
        } else {
            format!("{} pendentes", of_day.len() - settled)
        };
        f.p.text(&today_line, r(c0.x + 88.0, c0.y + 44.0, kw - 96.0, 22.0), 15.0, Weight::Semibold, TEXT, Align::Left);

        let r7 = stats::overall_rate(&habits, &store.log, today.add(-6), today, today);
        let p7 = stats::overall_rate(&habits, &store.log, today.add(-13), today.add(-7), today);
        kpi_rate(f, r(x + kw + gap, y, kw, kh), "Últimos 7 dias", r7, p7, "semana anterior");
        let r30 = stats::overall_rate(&habits, &store.log, today.add(-29), today, today);
        let p30 = stats::overall_rate(&habits, &store.log, today.add(-59), today.add(-30), today);
        kpi_rate(f, r(x + 2.0 * (kw + gap), y, kw, kh), "Últimos 30 dias", r30, p30, "30 dias antes");
        let best = habits.iter().map(|h| (stats::habit_stats(h, &store.log, today).streak, h)).max_by_key(|(s, _)| *s);
        let c3 = r(x + 3.0 * (kw + gap), y, kw, kh);
        f.card(c3);
        f.p.text("Maior sequência ativa", r(c3.x + 18.0, c3.y + 16.0, kw - 30.0, 18.0), 12.5, Weight::Regular, DIM, Align::Left);
        match best {
            Some((s, h)) if s > 0 => {
                f.p.text(&format!("{s} {}", if s == 1 { "dia" } else { "dias" }), r(c3.x + 18.0, c3.y + 38.0, kw - 30.0, 30.0), 24.0, Weight::Semibold, TEXT, Align::Left);
                f.p.text(&h.name, r(c3.x + 18.0, c3.y + 70.0, kw - 30.0, 16.0), 12.0, Weight::Regular, DIM, Align::Left);
            }
            _ => {
                f.p.text("—", r(c3.x + 18.0, c3.y + 38.0, kw - 30.0, 30.0), 24.0, Weight::Semibold, FAINT, Align::Left);
            }
        }
        y += kh + 16.0;

        // --- Semanas e dias da semana.
        let ch = 230.0;
        let lw = (cw - gap) * 0.6;
        let left = r(x, y, lw, ch);
        f.card(left);
        f.heading("Consistência por semana", left.x + 18.0, left.y + 14.0, lw - 36.0);
        f.caption("Média de todos os hábitos nas últimas 12 semanas", r(left.x + 18.0, left.y + 34.0, lw - 36.0, 16.0));
        let weeks: Vec<(String, Option<f32>)> =
            stats::week_rates(&habits, &store.log, today, 12).into_iter().map(|(d, v)| (format!("{}/{:02}", d.ymd().2, d.ymd().1), v)).collect();
        charts::bars(f, r(left.x + 18.0, left.y + 60.0, lw - 36.0, ch - 74.0), &weeks, &rate_color, true);
        let right = r(x + lw + gap, y, cw - lw - gap, ch);
        f.card(right);
        f.heading("Por dia da semana", right.x + 18.0, right.y + 14.0, right.w - 36.0);
        f.caption("Últimos 90 dias", r(right.x + 18.0, right.y + 34.0, right.w - 36.0, 16.0));
        let wd = stats::overall_weekdays(&habits, &store.log, today, 90);
        let wd: Vec<(String, Option<f32>)> = crate::model::WEEKDAYS_SHORT.iter().zip(wd).map(|(l, v)| (l.to_string(), v)).collect();
        charts::bars(f, r(right.x + 18.0, right.y + 60.0, right.w - 36.0, ch - 74.0), &wd, &rate_color, true);
        y += ch + 16.0;

        // --- Ranking.
        let mut ranked: Vec<(&Habit, stats::HabitStats)> = habits.iter().map(|h| (*h, stats::habit_stats(h, &store.log, today))).collect();
        ranked.sort_by(|a, b| b.1.rate30.unwrap_or(-1.0).total_cmp(&a.1.rate30.unwrap_or(-1.0)));
        let row_h = 50.0;
        let rh = 64.0 + ranked.len() as f32 * row_h;
        let rank = r(x, y, cw, rh);
        f.card(rank);
        f.heading("Seus hábitos", rank.x + 18.0, rank.y + 14.0, 300.0);
        f.caption("Pela taxa dos últimos 30 dias · seguindo bem a partir de 80%", r(rank.x + 18.0, rank.y + 34.0, cw - 36.0, 16.0));
        let mut ry = rank.y + 58.0;
        let dots = 14;
        for (h, s) in &ranked {
            let id = format!("nav:habit:{}", h.id);
            let row = r(rank.x + 8.0, ry, cw - 16.0, row_h - 4.0);
            if f.is_hover(&id) {
                f.p.fill(row, 6.0, white(0.04));
            }
            badge(f, h, row.x + 24.0, row.cy(), 15.0);
            let name_w = (cw * 0.26).min(240.0);
            f.p.text(&h.name, r(row.x + 48.0, row.y + 6.0, name_w, 18.0), 13.5, Weight::Semibold, TEXT, Align::Left);
            f.p.text(&h.days_label(), r(row.x + 48.0, row.y + 25.0, name_w, 15.0), 11.5, Weight::Regular, FAINT, Align::Left);
            // Últimos 14 dias.
            let color = hex(&h.color);
            let mut dx = row.x + 48.0 + name_w + 12.0;
            for k in (0..dots).rev() {
                let d = today.add(-k);
                let cell = r(dx, row.cy() - 6.0, 12.0, 12.0);
                let c = match stats::day(h, &store.log, d, today) {
                    Day::Off => super::widgets::EMPTY,
                    Day::Skipped => white(0.2),
                    Day::Value(v) | Day::Open(v) => charts::shade(color, v),
                };
                f.p.fill(cell, 3.0, c);
                dx += 15.0;
            }
            let bar_x = dx + 16.0;
            let tail = 170.0;
            let bar_w = (row.right() - tail - bar_x).max(60.0);
            let rate = s.rate30.unwrap_or(0.0);
            charts::hbar(f, r(bar_x, row.cy() - 4.0, bar_w, 8.0), rate, rate_color(rate));
            let label = s.rate30.map(pct).unwrap_or_else(|| "—".into());
            f.p.text(&label, r(bar_x + bar_w + 10.0, row.y, 48.0, row.h), 13.5, Weight::Semibold, if s.rate30.is_some() { rate_color(rate) } else { FAINT }, Align::Left);
            let (tag, tag_c) = match s.rate30 {
                Some(v) if v >= 0.8 => ("Seguindo", GREEN),
                Some(v) if v < 0.5 => ("Atenção", super::widgets::RED),
                Some(_) => ("Oscilando", super::widgets::YELLOW),
                None => ("Novo", FAINT),
            };
            let tw = f.p.measure(tag, 11.0, Weight::Semibold) + 16.0;
            let tr = r(row.right() - 112.0, row.cy() - 10.0, tw, 20.0);
            f.p.fill(tr, 10.0, alpha(tag_c, 0.16));
            f.p.text(tag, tr, 11.0, Weight::Semibold, tag_c, Align::Center);
            f.p.text(&format!("{}🔥", s.streak), r(row.right() - 46.0, row.y, 40.0, row.h), 12.0, Weight::Regular, DIM, Align::Right);
            f.tip(r(row.right() - 46.0, row.y, 40.0, row.h), format!("Sequência atual: {} · melhor: {}", s.streak, s.best));
            f.hit(row, id);
            ry += row_h;
        }
        y += rh + 16.0;

        // --- Heatmap geral.
        let cell = 12.0;
        let gapc = 3.0;
        let weeks = (((cw - 36.0 - 30.0) / (cell + gapc)).floor() as i32).clamp(10, 53);
        let hh = 18.0 + 7.0 * (cell + gapc) + 80.0;
        let card = r(x, y, cw, hh);
        f.card(card);
        f.heading("Todos os hábitos, dia a dia", card.x + 18.0, card.y + 14.0, 400.0);
        charts::legend(f, card.right() - 18.0, card.y + 18.0, GREEN);
        let all = habits.clone();
        let log = &store.log;
        charts::heatmap(f, card.x + 18.0, card.y + 46.0, today, weeks, cell, gapc, GREEN, None, &|d: Date| {
            let v = stats::day_fraction(&all, log, d, today);
            let tip = match v {
                Some(v) => format!("{} · {} dos hábitos", d.short(), pct(v)),
                None => format!("{} · nada agendado", d.short()),
            };
            Cell { value: v, skipped: false, tip }
        });
        y += hh + 16.0;

        // --- Motivos.
        let reasons = stats::reasons(&habits, &store.log, today.add(-89));
        let missed: u32 = habits
            .iter()
            .map(|h| {
                let mut n = 0;
                let mut d = today.add(-89).max(h.created);
                while d < today {
                    if let Day::Value(v) = stats::day(h, &store.log, d, today) {
                        if v < 1.0 && stats::entry(&store.log, d, &h.id).and_then(|e| e.reason.as_ref()).is_none() {
                            n += 1;
                        }
                    }
                    d = d.add(1);
                }
                n
            })
            .sum();
        let shown = reasons.len().min(6);
        let mh = 70.0 + (shown.max(1) as f32) * 30.0 + if missed > 0 { 26.0 } else { 0.0 };
        let card = r(x, y, cw, mh);
        f.card(card);
        f.heading("Por que não deu", card.x + 18.0, card.y + 14.0, 400.0);
        f.caption("Motivos que você informou nos últimos 90 dias", r(card.x + 18.0, card.y + 34.0, cw - 36.0, 16.0));
        let mut my = card.y + 60.0;
        if reasons.is_empty() {
            f.caption("Nenhum motivo informado ainda. Ao dizer \"não vou fazer\" num lembrete, escolha o motivo.", r(card.x + 18.0, my, cw - 36.0, 22.0));
            my += 30.0;
        }
        let max = reasons.first().map_or(1, |r| r.1).max(1) as f32;
        for (reason, n) in reasons.iter().take(shown) {
            f.p.text(reason, r(card.x + 18.0, my, 200.0, 22.0), 13.0, Weight::Regular, TEXT, Align::Left);
            charts::hbar(f, r(card.x + 230.0, my + 7.0, (cw - 330.0) * (*n as f32 / max), 8.0), 1.0, alpha(super::widgets::ORANGE, 0.85));
            f.p.text(&format!("{n}x"), r(card.right() - 70.0, my, 52.0, 22.0), 13.0, Weight::Semibold, DIM, Align::Right);
            my += 30.0;
        }
        if missed > 0 {
            f.caption(&format!("Mais {missed} dias não feitos sem motivo informado."), r(card.x + 18.0, my, cw - 36.0, 20.0));
        }
        y += mh;
        y - y0
    }
}

fn nav_item(f: &mut Frame, y: f32, icon: &str, label: &str, selected: bool, id: &str) {
    let rc = r(12.0, y, SIDEBAR_W - 24.0, 34.0);
    if selected {
        f.p.fill(rc, 6.0, white(0.09));
        f.p.fill(r(rc.x, rc.y + 9.0, 3.0, 16.0), 1.5, f.accent);
    } else if f.is_hover(id) {
        f.p.fill(rc, 6.0, white(0.05));
    }
    f.p.icon(icon, rc.x + 22.0, rc.cy(), 13.0, TEXT);
    f.p.text(label, r(rc.x + 42.0, rc.y, rc.w - 50.0, rc.h), 13.5, Weight::Regular, TEXT, Align::Left);
    f.hit(rc, id);
}

/// Cartão de taxa com a comparação com o período anterior.
fn kpi_rate(f: &Frame, rc: R, title: &str, rate: Option<f32>, prev: Option<f32>, prev_label: &str) {
    f.card(rc);
    f.p.text(title, r(rc.x + 18.0, rc.y + 16.0, rc.w - 30.0, 18.0), 12.5, Weight::Regular, DIM, Align::Left);
    match rate {
        Some(v) => {
            f.p.text(&pct(v), r(rc.x + 18.0, rc.y + 38.0, rc.w - 30.0, 30.0), 24.0, Weight::Semibold, rate_color(v), Align::Left);
            if let Some(p) = prev {
                let diff = ((v - p) * 100.0).round() as i32;
                let (text, c) = match diff {
                    0 => (format!("igual à {prev_label}"), FAINT),
                    d if d > 0 => (format!("▲ {d} pts vs {prev_label}"), GREEN),
                    d => (format!("▼ {} pts vs {prev_label}", -d), super::widgets::RED),
                };
                f.p.text(&text, r(rc.x + 18.0, rc.y + 70.0, rc.w - 30.0, 16.0), 11.5, Weight::Regular, c, Align::Left);
            }
        }
        None => f.p.text("—", r(rc.x + 18.0, rc.y + 38.0, rc.w - 30.0, 30.0), 24.0, Weight::Semibold, FAINT, Align::Left),
    }
}

impl View for Dashboard {
    fn kind(&self) -> Kind {
        Kind::Dashboard
    }

    fn show(&mut self, screen: Screen, env: &Env) {
        match screen {
            Screen::Overview | Screen::Today { .. } | Screen::Snooze(_) => self.go(Page::Overview),
            Screen::Habit(id) => self.go(Page::Habit(id)),
            Screen::Editor { id, name } => {
                self.back = self.current_habit();
                self.go(Page::Editor(Box::new(Editor::new(env, id.as_deref(), &name))));
            }
        }
    }

    fn paint(&mut self, f: &mut Frame, env: &Env, w: f32, h: f32) -> f32 {
        self.paint_sidebar(f, env, h);
        let x = SIDEBAR_W + MARGIN;
        let cw = (w - x - MARGIN).max(300.0);
        let area = r(SIDEBAR_W + 1.0, 0.0, w - SIDEBAR_W - 1.0, h);
        f.p.clip(area);
        let saved = f.p.translate(0.0, -self.scroll);
        f.dy = -self.scroll;
        f.clip = Some(area);
        let y0 = 28.0;
        let used = match &mut self.page {
            Page::Overview => self.paint_overview(f, env, x, y0, cw),
            Page::Habit(id) => {
                let id = id.clone();
                detail::paint(f, env, &id, x, y0, cw)
            }
            Page::Editor(e) => e.paint(f, env, x, y0, cw),
        };
        f.p.restore(saved);
        f.p.pop_clip();
        f.dy = 0.0;
        f.clip = None;
        self.max_scroll = (y0 + used + MARGIN - h).max(0.0);
        if self.scroll > self.max_scroll {
            self.scroll = self.max_scroll;
        }
        // Barra de rolagem fina.
        if self.max_scroll > 0.0 {
            let track = h - 16.0;
            let thumb = (track * h / (h + self.max_scroll)).max(30.0);
            let ty = 8.0 + (track - thumb) * self.scroll / self.max_scroll;
            f.p.fill(r(w - 7.0, ty, 3.0, thumb), 1.5, white(0.22));
        }
        // Altura de todo o conteúdo (as capturas usam; a janela tem altura própria).
        h + self.max_scroll
    }

    fn click(&mut self, id: &str, cx: &mut Cx) {
        if let Some(rest) = id.strip_prefix("nav:") {
            match rest {
                "overview" => self.go(Page::Overview),
                "today" => cx.open.push(Screen::Today { focus: None, activate: true }),
                "new" => {
                    self.back = self.current_habit();
                    self.go(Page::Editor(Box::new(Editor::new(&cx.env, None, ""))));
                }
                "archived" => self.show_archived = !self.show_archived,
                _ => {
                    if let Some(hid) = rest.strip_prefix("habit:") {
                        self.go(Page::Habit(hid.to_string()));
                    }
                }
            }
            return;
        }
        match &mut self.page {
            Page::Overview => {}
            Page::Habit(hid) => {
                let hid = hid.clone();
                match detail::click(id, &hid, cx) {
                    detail::Next::Stay => {}
                    detail::Next::Edit => {
                        self.back = Some(hid.clone());
                        self.go(Page::Editor(Box::new(Editor::new(&cx.env, Some(&hid), ""))));
                    }
                    detail::Next::Overview => self.go(Page::Overview),
                }
            }
            Page::Editor(e) => match e.click(id, cx) {
                super::editor::Next::Stay => {}
                super::editor::Next::Saved(hid) => self.go(Page::Habit(hid)),
                super::editor::Next::Cancel => {
                    let back = self.back.take().filter(|b| cx.env.store().habit(b).is_some());
                    self.go(back.map_or(Page::Overview, Page::Habit));
                }
            },
        }
    }

    fn key(&mut self, vk: VIRTUAL_KEY, cx: &mut Cx) -> bool {
        if let Page::Editor(e) = &mut self.page {
            if vk == VK_ESCAPE {
                if !e.unfocus() {
                    let back = self.back.take().filter(|b| cx.env.store().habit(b).is_some());
                    self.go(back.map_or(Page::Overview, Page::Habit));
                }
                return true;
            }
            return e.key(vk, cx);
        }
        if vk == VK_ESCAPE && !matches!(self.page, Page::Overview) {
            self.go(Page::Overview);
            return true;
        }
        false
    }

    fn char(&mut self, unit: u16, cx: &mut Cx) -> bool {
        match &mut self.page {
            Page::Editor(e) => e.char(unit, cx),
            _ => false,
        }
    }

    fn wheel(&mut self, delta: f32) -> bool {
        let before = self.scroll;
        self.scroll = (self.scroll - delta * 80.0).clamp(0.0, self.max_scroll);
        self.scroll != before
    }
}

/// Texto curto de um dia de um hábito (dicas do heatmap).
pub fn day_tip(h: &Habit, env_log: &crate::model::Log, d: Date, today: Date) -> String {
    let date = d.short();
    let e = stats::entry(env_log, d, &h.id);
    match stats::day(h, env_log, d, today) {
        Day::Off => format!("{date} · fora dos dias do hábito"),
        Day::Skipped => format!("{date} · pulado"),
        Day::Open(v) if v > 0.0 => format!("{date} · hoje, {} de {}", e.map_or(0, |e| e.count), h.target),
        Day::Open(_) => format!("{date} · hoje, em aberto"),
        Day::Value(v) if v >= 1.0 => {
            let at = e.and_then(|e| e.marks.last()).map(|m| format!(" às {}", crate::model::hhmm(*m))).unwrap_or_default();
            format!("{date} · feito{at}")
        }
        Day::Value(v) => {
            let mut t = if v > 0.0 { format!("{date} · {} de {}", e.map_or(0, |e| e.count), h.target) } else { format!("{date} · não feito") };
            if let Some(reason) = e.and_then(|e| e.reason.as_ref()) {
                t.push_str(&format!("\nMotivo: {reason}"));
            } else if e.is_some_and(|e| e.mark == Some(Mark::Failed)) {
                t.push_str("\nsem motivo");
            }
            t
        }
    }
}
