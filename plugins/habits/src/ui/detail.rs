//! Página de um hábito: números, heatmap estilo GitHub e os gráficos.

use windows::core::HSTRING;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO};

use super::charts::{self, Cell};
use super::dashboard::day_tip;
use super::gfx::{hex, r, Align, Weight, R};
use super::today::{badge, QUICK_REASONS};
use super::widgets::{pct, rate_color, Btn, Frame, DIM, FAINT, TEXT};
use super::{menu, Cx};
use crate::model::{hhmm, Date, Mark, MONTHS_SHORT};
use crate::stats::{self, Day};
use crate::{launch, Env};

pub enum Next {
    Stay,
    Edit,
    Overview,
}

pub fn paint(f: &mut Frame, env: &Env, id: &str, x: f32, y0: f32, cw: f32) -> f32 {
    let (_, today) = env.now();
    let store = env.store();
    let Some(h) = store.habit(id).cloned() else {
        f.p.text("Este hábito não existe mais.", r(x, y0, cw, 24.0), 15.0, Weight::Regular, DIM, Align::Left);
        return 40.0;
    };
    let log = &store.log;
    let color = hex(&h.color);
    let s = stats::habit_stats(&h, log, today);
    let mut y = y0;

    // --- Cabeçalho.
    badge(f, &h, x + 28.0, y + 28.0, 28.0);
    f.p.text(&h.name, r(x + 70.0, y, cw - 300.0, 32.0), 24.0, Weight::Semibold, TEXT, Align::Left);
    let mut sub = vec![h.days_label()];
    if !h.reminders.is_empty() {
        sub.push(h.reminders.iter().map(|r| hhmm(r.time)).collect::<Vec<_>>().join(", "));
    }
    if h.target > 1 {
        sub.push(format!("meta: {} por dia", h.target_label(h.target)));
    }
    sub.push(format!("desde {}", h.created.short()));
    if h.archived {
        sub.push("arquivado".into());
    }
    f.p.text(&sub.join(" · "), r(x + 70.0, y + 34.0, cw - 300.0, 18.0), 13.0, Weight::Regular, DIM, Align::Left);
    f.button(r(x + cw - 136.0, y + 12.0, 96.0, 32.0), "Editar", Some("E70F"), Btn::Subtle, "edit");
    f.icon_button(x + cw - 18.0, y + 28.0, 32.0, "E712", None, false, "dmore", "Mais");
    y += 68.0;
    if !h.links.is_empty() {
        let mut lx = x;
        for (i, l) in h.links.iter().enumerate() {
            let label = format!("Abrir {}", l.title());
            let w = f.p.measure(&label, 13.0, Weight::Regular) + 44.0;
            f.button(r(lx, y, w, 30.0), &label, Some("E8A7"), Btn::Subtle, &format!("link:{i}"));
            lx += w + 8.0;
        }
        y += 44.0;
    }

    // --- Cartões.
    let gap = 12.0;
    let kw = (cw - 4.0 * gap) / 5.0;
    let kh = 96.0;
    let days = |n: u32| format!("{n} {}", if n == 1 { "dia" } else { "dias" });
    kpi(f, r(x, y, kw, kh), "Sequência atual", &days(s.streak), TEXT, if s.streak > 0 && s.streak == s.best { "seu recorde" } else { "" });
    kpi(f, r(x + kw + gap, y, kw, kh), "Melhor sequência", &days(s.best), TEXT, "");
    let r30 = s.rate30.map(pct).unwrap_or_else(|| "—".into());
    kpi(f, r(x + 2.0 * (kw + gap), y, kw, kh), "Últimos 30 dias", &r30, s.rate30.map_or(FAINT, rate_color), "");
    let all = s.rate_all.map(pct).unwrap_or_else(|| "—".into());
    let all_sub = format!("{} de {} dias", s.done, s.counted);
    kpi(f, r(x + 3.0 * (kw + gap), y, kw, kh), "Desde o início", &all, s.rate_all.map_or(FAINT, rate_color), &all_sub);
    let c4 = r(x + 4.0 * (kw + gap), y, kw, kh);
    let strength_label = match s.strength {
        v if v >= 0.8 => "consolidado",
        v if v >= 0.5 => "ganhando força",
        v if v >= 0.2 => "começando",
        _ => "fraco",
    };
    kpi(f, c4, "Força do hábito", &pct(s.strength), TEXT, strength_label);
    charts::ring(f, c4.right() - 30.0, c4.y + 58.0, 14.0, 3.5, s.strength, color, "", 1.0);
    f.tip(c4, "Média que pesa mais os dias recentes (como no Loop):\n30 dias seguidos levam a 80%; falhas puxam para baixo\naos poucos, sem zerar tudo como a sequência.");
    y += kh + 16.0;

    // --- Heatmap.
    let cell = 13.0;
    let gapc = 3.0;
    let weeks = (((cw - 36.0 - 30.0) / (cell + gapc)).floor() as i32).clamp(10, 53);
    let hh = 18.0 + 7.0 * (cell + gapc) + 84.0;
    let card = r(x, y, cw, hh);
    f.card(card);
    f.heading("Histórico", card.x + 18.0, card.y + 14.0, 300.0);
    charts::legend(f, card.right() - 18.0, card.y + 18.0, color);
    let hd = h.clone();
    charts::heatmap(f, card.x + 18.0, card.y + 46.0, today, weeks, cell, gapc, color, Some("cell"), &|d: Date| {
        let day = stats::day(&hd, log, d, today);
        let value = match day {
            Day::Off => {
                // Fora dos dias, mas fez mesmo assim: aparece.
                let c = stats::entry(log, d, &hd.id).map_or(0, |e| e.count);
                (c > 0).then(|| (c as f32 / hd.target.max(1) as f32).min(1.0))
            }
            Day::Skipped => Some(0.0),
            Day::Value(v) | Day::Open(v) => Some(v),
        };
        Cell { value, skipped: day == Day::Skipped, tip: day_tip(&hd, log, d, today) }
    });
    f.caption("Clique num dia para corrigir (feito, pulado ou não feito, com motivo).", r(card.x + 18.0, card.bottom() - 30.0, cw - 36.0, 16.0));
    y += hh + 16.0;

    // --- Dia da semana e horário.
    let ch = 220.0;
    let half = (cw - gap) / 2.0;
    let left = r(x, y, half, ch);
    f.card(left);
    f.heading("Por dia da semana", left.x + 18.0, left.y + 14.0, half - 36.0);
    let wd = stats::weekday_rates(&h, log, today);
    let best = wd.iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v))).max_by(|a, b| a.1.total_cmp(&b.1));
    let worst = wd.iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v))).min_by(|a, b| a.1.total_cmp(&b.1));
    let summary = match (best, worst) {
        (Some(b), Some(w)) if b.0 != w.0 => format!(
            "Mais forte: {} ({}) · mais fraco: {} ({})",
            crate::model::WEEKDAYS_SHORT[b.0],
            pct(b.1),
            crate::model::WEEKDAYS_SHORT[w.0],
            pct(w.1)
        ),
        _ => "Ainda poucos dias para comparar".into(),
    };
    f.caption(&summary, r(left.x + 18.0, left.y + 34.0, half - 36.0, 16.0));
    let wd: Vec<(String, Option<f32>)> =
        crate::model::WEEKDAYS_SHORT.iter().enumerate().map(|(i, l)| (l.to_string(), if h.days[i] { wd[i] } else { None })).collect();
    charts::bars(f, r(left.x + 18.0, left.y + 60.0, half - 36.0, ch - 74.0), &wd, &|_| color, true);
    let right = r(x + half + gap, y, half, ch);
    f.card(right);
    f.heading("Horário em que você marca", right.x + 18.0, right.y + 14.0, half - 36.0);
    let hist = stats::hour_histogram(&h, log);
    let total: u32 = hist.iter().sum();
    if total == 0 {
        f.caption("Aparece conforme você marca o hábito.", r(right.x + 18.0, right.y + 34.0, half - 36.0, 16.0));
    } else {
        let peak = hist.iter().enumerate().max_by_key(|(_, c)| **c).map(|(i, _)| i).unwrap_or(0);
        f.caption(&format!("Mais comum entre {peak}h e {}h · {total} marcações", peak + 1), r(right.x + 18.0, right.y + 34.0, half - 36.0, 16.0));
        charts::hours(f, r(right.x + 18.0, right.y + 64.0, half - 36.0, ch - 78.0), &hist, color);
    }
    y += ch + 16.0;

    // --- Força e meses.
    let left = r(x, y, half, ch);
    f.card(left);
    f.heading("Força do hábito", left.x + 18.0, left.y + 14.0, half - 36.0);
    f.caption("Últimos 90 dias", r(left.x + 18.0, left.y + 34.0, half - 36.0, 16.0));
    let series = stats::strength_series(&h, log, today, 90);
    charts::line(f, r(left.x + 12.0, left.y + 58.0, half - 30.0, ch - 70.0), &series, color);
    let right = r(x + half + gap, y, half, ch);
    f.card(right);
    f.heading("Por mês", right.x + 18.0, right.y + 14.0, half - 36.0);
    f.caption("Taxa de cada mês (últimos 12)", r(right.x + 18.0, right.y + 34.0, half - 36.0, 16.0));
    let months: Vec<(String, Option<f32>)> =
        stats::month_rates(&h, log, today, 12).into_iter().map(|(_, m, v)| (MONTHS_SHORT[m as usize - 1].to_string(), v)).collect();
    charts::bars(f, r(right.x + 18.0, right.y + 60.0, half - 36.0, ch - 74.0), &months, &rate_color, false);
    y += ch + 16.0;

    // --- Quando não deu.
    let fails = stats::failures(&h, log, today, 10);
    let fh = 70.0 + fails.len().max(1) as f32 * 28.0;
    let card = r(x, y, cw, fh);
    f.card(card);
    f.heading("Quando não deu", card.x + 18.0, card.y + 14.0, 300.0);
    f.caption(&format!("{} dias não feitos · {} pulados · desde {}", s.failed, s.skipped, h.created.short()), r(card.x + 18.0, card.y + 34.0, cw - 36.0, 16.0));
    let mut fy = card.y + 58.0;
    if fails.is_empty() {
        f.caption("Nenhum dia perdido. Continue assim!", r(card.x + 18.0, fy, cw - 36.0, 22.0));
    }
    for (d, count, reason) in &fails {
        let wd = crate::model::WEEKDAYS_SHORT[d.weekday()].to_lowercase();
        f.p.text(&format!("{wd}, {}", d.short()), r(card.x + 18.0, fy, 120.0, 22.0), 13.0, Weight::Regular, TEXT, Align::Left);
        let what = if *count > 0 { format!("{count} de {}", h.target_label(h.target)) } else { "não feito".into() };
        f.p.text(&what, r(card.x + 140.0, fy, 140.0, 22.0), 13.0, Weight::Regular, DIM, Align::Left);
        let (txt, c) = match reason {
            Some(t) => (t.clone(), TEXT),
            None => ("sem motivo".to_string(), FAINT),
        };
        f.p.text(&txt, r(card.x + 290.0, fy, cw - 310.0, 22.0), 13.0, Weight::Regular, c, Align::Left);
        fy += 28.0;
    }
    y += fh;
    y - y0
}

fn kpi(f: &Frame, rc: R, title: &str, value: &str, color: super::gfx::Color, sub: &str) {
    f.card(rc);
    f.p.text(title, r(rc.x + 16.0, rc.y + 16.0, rc.w - 28.0, 18.0), 12.5, Weight::Regular, DIM, Align::Left);
    f.p.text(value, r(rc.x + 16.0, rc.y + 38.0, rc.w - 28.0, 30.0), 22.0, Weight::Semibold, color, Align::Left);
    if !sub.is_empty() {
        f.p.text(sub, r(rc.x + 16.0, rc.y + 68.0, rc.w - 28.0, 16.0), 11.5, Weight::Regular, FAINT, Align::Left);
    }
}

pub fn click(id: &str, hid: &str, cx: &mut Cx) -> Next {
    let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
    match verb {
        "edit" => return Next::Edit,
        "link" => {
            let link = cx.env.store().habit(hid).and_then(|h| h.links.get(rest.parse::<usize>().unwrap_or(0)).cloned());
            if let Some(l) = link {
                launch::open(&l);
            }
        }
        "dmore" => return more(hid, cx),
        "cell" => {
            if let Some(d) = Date::parse(rest) {
                edit_day(hid, d, cx);
            }
        }
        _ => {}
    }
    Next::Stay
}

fn more(hid: &str, cx: &mut Cx) -> Next {
    let (archived, name) = {
        let store = cx.env.store();
        let Some(h) = store.habit(hid) else { return Next::Overview };
        (h.archived, h.name.clone())
    };
    let mut items: Vec<(&str, String)> = Vec::new();
    if !archived {
        items.push(("up", "Mover para cima".into()));
        items.push(("down", "Mover para baixo".into()));
        items.push(("-", String::new()));
        items.push(("archive", "Arquivar (para de lembrar, guarda o histórico)".into()));
    } else {
        items.push(("unarchive", "Desarquivar".into()));
    }
    items.push(("delete", "Excluir…".into()));
    let Some(choice) = menu(cx.hwnd, &items) else { return Next::Stay };
    match choice.as_str() {
        "up" => cx.env.store().reorder(hid, -1),
        "down" => cx.env.store().reorder(hid, 1),
        "archive" => cx.env.store().set_archived(hid, true),
        "unarchive" => cx.env.store().set_archived(hid, false),
        "delete" => {
            let text = HSTRING::from(format!("Excluir \"{name}\" e todo o histórico dele?\n\nIsso não pode ser desfeito. Para só parar os lembretes, use Arquivar."));
            let answer = unsafe { MessageBoxW(Some(cx.hwnd), &text, &HSTRING::from("Excluir hábito"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) };
            if answer != IDYES {
                return Next::Stay;
            }
            cx.env.store().delete(hid);
            cx.changed(Some(hid));
            return Next::Overview;
        }
        _ => return Next::Stay,
    }
    cx.changed(Some(hid));
    Next::Stay
}

/// Menu de um dia do heatmap: feito, pulado, não feito (com motivo) ou limpar.
fn edit_day(hid: &str, d: Date, cx: &mut Cx) {
    let (_, today) = cx.env.now();
    if d > today {
        return;
    }
    let (state, target) = {
        let store = cx.env.store();
        let Some(h) = store.habit(hid) else { return };
        let e = store.entry(d, hid).cloned();
        (e, h.target.max(1))
    };
    let count = state.as_ref().map_or(0, |e| e.count);
    let mark = state.as_ref().and_then(|e| e.mark);
    let check = |on: bool, s: &str| if on { format!("✓ {s}") } else { s.to_string() };
    let title = format!("{} · {}", crate::model::WEEKDAYS_SHORT[d.weekday()], d.short());
    let mut items: Vec<(&str, String)> = vec![("title", title), ("-", String::new())];
    items.push(("done", check(count >= target, "Feito")));
    if target > 1 {
        items.push(("plus", format!("+1 ({count} de {target})")));
        if count > 0 {
            items.push(("minus", "−1".into()));
        }
    }
    items.push(("skip", check(mark == Some(Mark::Skipped), "Pulado")));
    items.push(("fail", check(mark == Some(Mark::Failed) && state.as_ref().and_then(|e| e.reason.as_ref()).is_none(), "Não feito (sem motivo)")));
    let reason_ids = ["r0", "r1", "r2", "r3", "r4", "r5"];
    for (i, q) in QUICK_REASONS.iter().enumerate() {
        let on = state.as_ref().and_then(|e| e.reason.as_deref()).is_some_and(|r| r.eq_ignore_ascii_case(q));
        items.push((reason_ids[i], check(on, &format!("Não feito · {q}"))));
    }
    items.push(("-", String::new()));
    items.push(("clear", "Limpar o dia".into()));
    let Some(choice) = menu(cx.hwnd, &items) else { return };
    {
        let mut store = cx.env.store();
        match choice.as_str() {
            "done" => store.set_complete(d, hid),
            "plus" => {
                let e = store.entry_mut(d, hid);
                if e.count < target {
                    e.count += 1;
                }
                e.mark = None;
                e.reason = None;
                store.save_log();
            }
            "minus" => {
                let e = store.entry_mut(d, hid);
                e.count = e.count.saturating_sub(1);
                e.marks.pop();
                store.prune(d);
                store.save_log();
            }
            "skip" => store.set_mark(d, hid, Mark::Skipped, None),
            "fail" => store.set_mark(d, hid, Mark::Failed, None),
            "clear" => store.clear_day(d, hid),
            other => {
                if let Some(i) = reason_ids.iter().position(|r| *r == other) {
                    store.set_mark(d, hid, Mark::Failed, Some(QUICK_REASONS[i].to_string()));
                } else {
                    return;
                }
            }
        }
    }
    cx.changed(Some(hid));
}
