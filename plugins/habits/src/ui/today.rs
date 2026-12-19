//! Janela "Hoje": os hábitos do dia, para se orientar (abre sozinha no começo do dia).

use island_ui::textedit::{Key, TextEdit};
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_RETURN};

use super::charts;
use super::gfx::{alpha, r, white, Align, Weight};
use super::widgets::{Btn, Frame, CARD, CARD_HOVER, DIM, FAINT, GREEN, TEXT};
use super::{menu, Cx, Kind, Screen, View};
use crate::model::{hhmm, minute_of, Habit, Mark};
use crate::{launch, schedule, Env};

pub const QUICK_REASONS: [&str; 6] = ["Sem tempo", "Cansado", "Doente", "Viagem", "Esqueci", "Sem vontade"];

const WEEKDAY_TITLE: [&str; 7] = ["Segunda-feira", "Terça-feira", "Quarta-feira", "Quinta-feira", "Sexta-feira", "Sábado", "Domingo"];

const PAD: f32 = 18.0;
const HEADER_H: f32 = 78.0;
const ROW_H: f32 = 58.0;
const REASON_H: f32 = 150.0;

pub struct Today {
    /// Hábito com o painel "por que não deu?" aberto, e o texto do motivo.
    reason: Option<(String, TextEdit)>,
    focus: bool,
    scroll: f32,
    max_scroll: f32,
}

/// Círculo colorido com o ícone do hábito.
pub fn badge(f: &Frame, h: &Habit, cx: f32, cy: f32, radius: f32) {
    let color = super::gfx::hex(&h.color);
    f.p.circle(cx, cy, radius, alpha(color, 0.22));
    f.p.icon(&h.icon, cx, cy, radius * 0.95, color);
}

/// Linha de estado de um hábito hoje ("2 de 3 copos · próximo às 16:00").
pub fn status_line(env: &Env, h: &Habit) -> String {
    let (now, day) = env.now();
    let cfg = env.cfg();
    let store = env.store();
    let e = store.entry(day, &h.id);
    let count = e.map_or(0, |e| e.count);
    let target = h.target.max(1);
    match e.and_then(|e| e.mark) {
        Some(Mark::Skipped) => return "Pulado hoje".into(),
        Some(Mark::Failed) => {
            return match e.and_then(|e| e.reason.clone()) {
                Some(reason) => format!("Não feito · {reason}"),
                None => "Não feito hoje".into(),
            }
        }
        None => {}
    }
    if count >= target {
        let at = e.and_then(|e| e.marks.last().copied()).map(|m| format!(" às {}", hhmm(m))).unwrap_or_default();
        return if target > 1 { format!("Feito · {}{at}", h.target_label(target)) } else { format!("Feito{at}") };
    }
    let mut parts = Vec::new();
    if target > 1 {
        parts.push(format!("{count} de {}", h.target_label(target)));
    }
    if let Some(until) = store.snoozed_until(&h.id) {
        parts.push(format!("adiado até {}", hhmm(minute_of(until))));
    } else if let Some(t) = schedule::next_reminder(h, now, cfg.day_start) {
        parts.push(format!("próximo às {}", hhmm(t)));
    } else if h.reminders.is_empty() {
        parts.push("a qualquer hora".into());
    } else {
        parts.push("pendente".into());
    }
    parts.join(" · ")
}

fn group_of(h: &Habit) -> usize {
    match h.first_time() {
        Some(t) if t < 12 * 60 => 0,
        Some(t) if t < 18 * 60 => 1,
        Some(_) => 2,
        None => 3,
    }
}

const GROUPS: [&str; 4] = ["MANHÃ", "TARDE", "NOITE", "A QUALQUER HORA"];

impl Today {
    pub fn new(screen: Screen, env: &Env) -> Today {
        let mut t = Today { reason: None, focus: false, scroll: 0.0, max_scroll: 0.0 };
        t.show(screen, env);
        t
    }

    fn save_reason(&mut self, cx: &mut Cx) {
        if let Some((id, edit)) = self.reason.take() {
            let text = edit.text.trim().to_string();
            cx.env.fail(&id, (!text.is_empty()).then_some(text));
            cx.changed(Some(&id));
        }
        self.focus = false;
    }

    fn more(&mut self, id: &str, cx: &mut Cx) {
        let (count, marked) = {
            let (_, day) = cx.env.now();
            let store = cx.env.store();
            let e = store.entry(day, id);
            (e.map_or(0, |e| e.count), e.is_some_and(|e| e.mark.is_some()))
        };
        let mut items: Vec<(&str, String)> = vec![
            ("snooze", "Adiar até…".into()),
            ("-", String::new()),
            ("skip", "Pular hoje (não conta nem quebra a sequência)".into()),
            ("fail", "Não vou fazer hoje…".into()),
        ];
        if count > 0 || marked {
            items.push(("-", String::new()));
            items.push(("undo", "Desfazer a última marcação".into()));
        }
        items.push(("-", String::new()));
        items.push(("view", "Ver no painel".into()));
        items.push(("edit", "Editar hábito".into()));
        let Some(choice) = menu(cx.hwnd, &items) else { return };
        match choice.as_str() {
            "snooze" => {
                cx.open.push(Screen::Snooze(id.to_string()));
                return;
            }
            "skip" => cx.env.skip(id),
            "undo" => cx.env.undo(id),
            "fail" => {
                self.reason = Some((id.to_string(), TextEdit::default()));
                self.focus = true;
                return;
            }
            "view" => {
                cx.open.push(Screen::Habit(id.to_string()));
                return;
            }
            "edit" => {
                cx.open.push(Screen::Editor { id: Some(id.to_string()), name: String::new() });
                return;
            }
            _ => return,
        }
        cx.changed(Some(id));
    }

    fn paint_row(&self, f: &mut Frame, env: &Env, h: &Habit, y: f32, w: f32) -> f32 {
        let (_, day) = env.now();
        let (count, settled, done) = {
            let store = env.store();
            let c = store.count(day, &h.id);
            (c, store.settled(day, h), c >= h.target.max(1))
        };
        let editing = self.reason.as_ref().is_some_and(|(id, _)| id == &h.id);
        let height = ROW_H + if editing { REASON_H } else { 0.0 };
        let card = r(PAD, y, w - 2.0 * PAD, height);
        let row_id = format!("open:{}", h.id);
        f.p.fill(card, 10.0, if f.is_hover(&row_id) { CARD_HOVER } else { CARD });
        f.p.stroke(card, 10.0, white(0.045), 1.0);
        let color = super::gfx::hex(&h.color);
        badge(f, h, PAD + 30.0, y + ROW_H / 2.0, 18.0);

        // À direita: marcar, mais e os links.
        let right = card.right() - 26.0;
        let cy = y + ROW_H / 2.0;
        let check_id = if settled { format!("undo:{}", h.id) } else { format!("done:{}", h.id) };
        let hover = f.is_hover(&check_id);
        if done {
            f.p.circle(right, cy, 15.0, if hover { alpha(GREEN, 0.8) } else { GREEN });
            f.p.icon("E73E", right, cy, 13.0, super::gfx::rgba(0, 0, 0, 0.85));
        } else if settled {
            f.p.circle(right, cy, 15.0, white(if hover { 0.16 } else { 0.1 }));
            f.p.icon("E711", right, cy, 11.0, DIM);
        } else {
            f.p.circle(right, cy, 15.0, if hover { alpha(color, 0.3) } else { white(0.04) });
            f.p.ring_stroke(right, cy, 14.0, white(0.35), 1.5);
            if h.target > 1 {
                f.p.arc(right, cy, 14.0, count as f32 / h.target as f32, color, 3.0);
                f.p.text("+1", r(right - 15.0, cy - 15.0, 30.0, 30.0), 11.5, Weight::Semibold, TEXT, Align::Center);
            } else if hover {
                f.p.icon("E73E", right, cy, 13.0, TEXT);
            }
        }
        f.hit(r(right - 18.0, cy - 18.0, 36.0, 36.0), check_id);
        let tip = if settled {
            "Desfazer"
        } else if h.target > 1 {
            "+1"
        } else {
            "Marcar como feito"
        };
        f.tip(r(right - 18.0, cy - 18.0, 36.0, 36.0), tip);
        let mut x = right - 38.0;
        f.icon_button(x, cy, 30.0, "E712", None, false, &format!("more:{}", h.id), "Adiar, pular, não fiz…");
        for (i, l) in h.links.iter().enumerate().take(2) {
            x -= 34.0;
            f.icon_button(x, cy, 30.0, "E8A7", Some(color), false, &format!("link:{}:{i}", h.id), &format!("Abrir {}", l.title()));
        }

        // Nome e estado.
        let tx = PAD + 58.0;
        let tw = x - 20.0 - tx;
        let name_c = if settled && !done { DIM } else { TEXT };
        f.p.text(&h.name, r(tx, y + 10.0, tw, 20.0), 14.5, Weight::Semibold, name_c, Align::Left);
        let status = status_line(env, h);
        let status_c = if done { GREEN } else { DIM };
        f.p.text(&status, r(tx, y + 31.0, tw, 17.0), 12.0, Weight::Regular, status_c, Align::Left);
        f.hit(r(card.x, y, tw + (tx - card.x), ROW_H), row_id.clone());
        f.tip(r(tx, y + 6.0, tw.min(f.p.measure(&h.name, 14.5, Weight::Semibold)), 26.0), "Ver no painel");

        if let Some((_, edit)) = self.reason.as_ref().filter(|_| editing) {
            let ry = y + ROW_H;
            f.p.line(card.x + 14.0, ry, card.right() - 14.0, ry, white(0.06), 1.0);
            f.p.text("Por que não deu hoje?", r(tx - 44.0, ry + 8.0, 300.0, 18.0), 12.5, Weight::Semibold, DIM, Align::Left);
            let mut cx = tx - 44.0;
            let mut cyy = ry + 32.0;
            for q in QUICK_REASONS {
                let cw = f.p.measure(q, 12.5, Weight::Regular) + 22.0;
                if cx + cw > card.right() - 12.0 {
                    cx = tx - 44.0;
                    cyy += 30.0;
                }
                let on = edit.text.trim().eq_ignore_ascii_case(q);
                f.chip(r(cx, cyy, cw, 24.0), q, on, color, &format!("chip:{q}"));
                cx += cw + 6.0;
            }
            let fy = ry + REASON_H - 42.0;
            let bw = 78.0;
            let fw = card.w - 28.0 - 2.0 * bw - 12.0;
            f.focus = self.focus.then(|| "field:reason".to_string());
            f.field(r(card.x + 14.0, fy, fw, 30.0), edit, "Outro motivo (opcional)", "field:reason");
            f.button(r(card.x + 14.0 + fw + 6.0, fy, bw, 30.0), "Salvar", None, Btn::Accent, "rsave");
            f.button(r(card.x + 14.0 + fw + 12.0 + bw, fy, bw, 30.0), "Cancelar", None, Btn::Subtle, "rcancel");
        }
        height
    }
}

impl View for Today {
    fn kind(&self) -> Kind {
        Kind::Today
    }

    fn show(&mut self, screen: Screen, _env: &Env) {
        if let Screen::Today { focus: Some(id), .. } = screen {
            self.reason = Some((id, TextEdit::default()));
            self.focus = true;
        }
    }

    fn paint(&mut self, f: &mut Frame, env: &Env, w: f32, h: f32) -> f32 {
        let (_, day) = env.now();
        let habits: Vec<Habit> = env.store().of_day(day).into_iter().cloned().collect();
        let (settled, done) = {
            let store = env.store();
            (habits.iter().filter(|h| store.settled(day, h)).count(), habits.iter().filter(|h| store.count(day, &h.id) >= h.target.max(1)).count())
        };

        // Fundo levemente escuro por cima do acrílico (legível sobre qualquer papel de parede).
        f.p.fill(r(0.0, 0.0, w, h), 0.0, super::gfx::rgba(0x1C, 0x1C, 0x1E, 0.72));

        // Cabeçalho (arrasta a janela).
        let (_, m, d) = day.ymd();
        let title = format!("{}, {d} de {}", WEEKDAY_TITLE[day.weekday()], crate::model::MONTHS_LONG[m as usize - 1]);
        f.p.text(&title, r(PAD, 18.0, w - 140.0, 24.0), 17.0, Weight::Semibold, TEXT, Align::Left);
        let sub = if habits.is_empty() {
            "Nenhum hábito para hoje".to_string()
        } else if settled == habits.len() {
            format!("Tudo resolvido hoje · {done} de {} feitos", habits.len())
        } else {
            format!("{done} de {} feitos · {} pendentes", habits.len(), habits.len() - settled)
        };
        f.p.text(&sub, r(PAD, 44.0, w - 140.0, 18.0), 12.5, Weight::Regular, DIM, Align::Left);
        if !habits.is_empty() {
            let frac = done as f32 / habits.len() as f32;
            charts::ring(f, w - 82.0, 38.0, 19.0, 4.0, frac, GREEN, &format!("{done}/{}", habits.len()), 11.0);
        }
        f.icon_button(w - 30.0, 24.0, 28.0, "E711", None, false, "close", "Fechar (Esc)");

        // Corpo rolável.
        let body = r(0.0, HEADER_H, w, (h - HEADER_H).max(0.0));
        f.p.clip(body);
        let saved = f.p.translate(0.0, -self.scroll);
        f.dy = -self.scroll;
        f.clip = Some(body);
        let mut y = HEADER_H;
        if habits.is_empty() {
            f.p.text_wrap(
                "Crie hábitos no painel: escolha os dias, os horários dos lembretes e o que abrir ao clicar.",
                r(PAD, y, w - 2.0 * PAD, 40.0),
                12.5,
                Weight::Regular,
                DIM,
            );
            y += 48.0;
        }
        for (g, label) in GROUPS.iter().enumerate() {
            let group: Vec<&Habit> = habits.iter().filter(|h| group_of(h) == g).collect();
            if group.is_empty() {
                continue;
            }
            f.p.text(label, r(PAD + 2.0, y, 200.0, 16.0), 11.0, Weight::Semibold, FAINT, Align::Left);
            y += 22.0;
            for h in group {
                y += self.paint_row(f, env, h, y, w) + 8.0;
            }
            y += 6.0;
        }
        y += 2.0;
        f.button(r(PAD, y, 150.0, 32.0), "Abrir painel", Some("E9D2"), Btn::Subtle, "dash");
        f.button(r(w - PAD - 140.0, y, 140.0, 32.0), "Novo hábito", Some("E710"), Btn::Plain, "new");
        y += 32.0 + PAD;
        f.p.restore(saved);
        f.p.pop_clip();
        f.dy = 0.0;
        f.clip = None;
        self.max_scroll = (y - h).max(0.0);
        self.scroll = self.scroll.min(self.max_scroll);
        // Borda sutil (a janela não tem moldura).
        f.p.stroke(r(0.0, 0.0, w, h), 8.0, white(0.1), 1.0);
        y
    }

    fn click(&mut self, id: &str, cx: &mut Cx) {
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        match verb {
            "close" => cx.close = true,
            "done" => {
                cx.env.done(rest);
                cx.changed(Some(rest));
            }
            "undo" => {
                cx.env.undo(rest);
                cx.changed(Some(rest));
            }
            "more" => self.more(rest, cx),
            "link" => {
                let (hid, i) = rest.rsplit_once(':').unwrap_or((rest, "0"));
                let link = cx.env.store().habit(hid).and_then(|h| h.links.get(i.parse::<usize>().unwrap_or(0)).cloned());
                if let Some(l) = link {
                    launch::open(&l);
                }
            }
            "open" => cx.open.push(Screen::Habit(rest.to_string())),
            "chip" => {
                if let Some((_, edit)) = self.reason.as_mut() {
                    if edit.text.trim().eq_ignore_ascii_case(rest) {
                        edit.set("");
                    } else {
                        edit.set(rest);
                    }
                }
                self.focus = true;
            }
            "field" => self.focus = true,
            "rsave" => self.save_reason(cx),
            "rcancel" => {
                self.reason = None;
                self.focus = false;
            }
            "dash" => cx.open.push(Screen::Overview),
            "new" => cx.open.push(Screen::Editor { id: None, name: String::new() }),
            _ => self.focus = false,
        }
    }

    fn key(&mut self, vk: VIRTUAL_KEY, cx: &mut Cx) -> bool {
        if self.reason.is_none() {
            return false;
        }
        if vk == VK_ESCAPE {
            self.reason = None;
            self.focus = false;
            return true;
        }
        if vk == VK_RETURN {
            self.save_reason(cx);
            return true;
        }
        if !self.focus {
            return false;
        }
        let hwnd = cx.hwnd;
        match self.reason.as_mut() {
            Some((_, edit)) => edit.on_key(vk, hwnd) != Key::NotHandled,
            None => false,
        }
    }

    fn char(&mut self, unit: u16, _cx: &mut Cx) -> bool {
        if !self.focus || unit < 0x20 {
            return false;
        }
        self.reason.as_mut().is_some_and(|(_, edit)| edit.on_char(unit))
    }

    fn wheel(&mut self, delta: f32) -> bool {
        let before = self.scroll;
        self.scroll = (self.scroll - delta * 60.0).clamp(0.0, self.max_scroll);
        self.scroll != before
    }

    fn drag_at(&self, _x: f32, y: f32) -> bool {
        y < HEADER_H - 8.0
    }
}
