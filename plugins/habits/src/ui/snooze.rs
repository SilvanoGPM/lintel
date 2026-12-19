//! "Adiar até que horas?": horários sugeridos e um campo para digitar outro.

use island_ui::textedit::{Key, TextEdit};
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_RETURN};

use super::gfx::{alpha, hex, r, rgba, white, Align, Weight};
use super::today::badge;
use super::widgets::{Btn, Frame, DIM, FAINT, RED, TEXT};
use super::{Cx, Kind, Screen, View};
use crate::model::{hhmm, minute_of, until_label, Stamp};
use crate::{schedule, Env};

const PAD: f32 = 18.0;
const SLOTS: usize = 8;

pub struct SnoozePick {
    id: String,
    edit: TextEdit,
    error: Option<String>,
}

impl SnoozePick {
    pub fn new(screen: Screen, env: &Env) -> SnoozePick {
        let mut s = SnoozePick { id: String::new(), edit: TextEdit::default(), error: None };
        s.show(screen, env);
        s
    }

    fn apply(&mut self, until: Stamp, cx: &mut Cx) {
        cx.env.snooze_until(&self.id, until);
        cx.changed(Some(&self.id));
        cx.close = true;
    }

    fn confirm(&mut self, cx: &mut Cx) {
        let (now, _) = cx.env.now();
        match schedule::snooze_target(&self.edit.text, now, cx.env.cfg().day_start) {
            Ok(t) => self.apply(t, cx),
            Err(e) => self.error = Some(e.to_string()),
        }
    }
}

impl View for SnoozePick {
    fn kind(&self) -> Kind {
        Kind::Snooze
    }

    fn show(&mut self, screen: Screen, _env: &Env) {
        if let Screen::Snooze(id) = screen {
            self.id = id;
            self.edit = TextEdit::default();
            self.error = None;
        }
    }

    fn paint(&mut self, f: &mut Frame, env: &Env, w: f32, h: f32) -> f32 {
        let (now, _) = env.now();
        let day_start = env.cfg().day_start;
        let habit = env.store().habit(&self.id).cloned();
        f.p.fill(r(0.0, 0.0, w, h), 0.0, rgba(0x1C, 0x1C, 0x1E, 0.78));

        let Some(hb) = habit else {
            f.p.text("Este hábito não existe mais.", r(PAD, PAD, w - 2.0 * PAD, 24.0), 13.0, Weight::Regular, DIM, Align::Left);
            f.icon_button(w - 26.0, 24.0, 26.0, "E711", None, false, "close", "Fechar (Esc)");
            return 70.0;
        };
        let color = hex(&hb.color);

        // Cabeçalho.
        badge(f, &hb, PAD + 16.0, PAD + 18.0, 16.0);
        f.p.text(&format!("Adiar \u{201C}{}\u{201D}", hb.name), r(PAD + 42.0, PAD, w - PAD - 90.0, 20.0), 14.5, Weight::Semibold, TEXT, Align::Left);
        f.p.text("Até que horas?", r(PAD + 42.0, PAD + 20.0, w - PAD - 90.0, 18.0), 12.5, Weight::Regular, DIM, Align::Left);
        f.icon_button(w - 26.0, 24.0, 26.0, "E711", None, false, "close", "Fechar (Esc)");
        let mut y = PAD + 52.0;

        // Sugestões: 4 por linha, com o horário e quanto falta.
        let slots = schedule::snooze_slots(now, day_start, SLOTS);
        let cols = 4.0;
        let gap = 6.0;
        let cw = (w - 2.0 * PAD - gap * (cols - 1.0)) / cols;
        let ch = 48.0;
        if slots.is_empty() {
            f.p.text("O dia dos hábitos está acabando.", r(PAD, y, w - 2.0 * PAD, 20.0), 12.5, Weight::Regular, FAINT, Align::Left);
            y += 28.0;
        }
        for (i, t) in slots.iter().enumerate() {
            let (col, row) = ((i % 4) as f32, (i / 4) as f32);
            let rc = r(PAD + col * (cw + gap), y + row * (ch + gap), cw, ch);
            let id = format!("at:{t}");
            let hover = f.is_hover(&id);
            f.p.fill(rc, 8.0, if hover { alpha(color, 0.28) } else { white(0.06) });
            f.p.stroke(rc, 8.0, if hover { alpha(color, 0.7) } else { white(0.06) }, 1.0);
            f.p.text(&hhmm(minute_of(*t)), r(rc.x, rc.y + 6.0, rc.w, 20.0), 14.5, Weight::Semibold, TEXT, Align::Center);
            f.p.text(&until_label(t - now), r(rc.x, rc.y + 26.0, rc.w, 16.0), 11.0, Weight::Regular, DIM, Align::Center);
            f.hit(rc, id);
        }
        if !slots.is_empty() {
            let rows = slots.len().div_ceil(4) as f32;
            y += rows * (ch + gap) + 8.0;
        }

        // Outro horário.
        f.p.text("Outro horário", r(PAD, y, 200.0, 18.0), 12.0, Weight::Semibold, FAINT, Align::Left);
        y += 22.0;
        let bw = 90.0;
        f.focus = Some("field:time".into());
        f.field(r(PAD, y, w - 2.0 * PAD - bw - 8.0, 34.0), &self.edit, "Ex.: 17:30, 1730 ou 17h", "field:time");
        f.button(r(w - PAD - bw, y, bw, 34.0), "Adiar", Some("E916"), Btn::Accent, "go");
        y += 42.0;
        let typed = self.edit.text.trim();
        let (hint, c) = if let Some(e) = &self.error {
            (e.clone(), RED)
        } else if typed.is_empty() {
            match schedule::next_reminder(&hb, now, day_start) {
                Some(t) => (format!("O próximo lembrete normal é às {}.", hhmm(t)), FAINT),
                None => ("Não há mais lembretes normais hoje.".to_string(), FAINT),
            }
        } else {
            match schedule::snooze_target(typed, now, day_start) {
                Ok(t) => (format!("Lembra às {} · {}", hhmm(minute_of(t)), until_label(t - now)), DIM),
                Err(e) => (e.to_string(), FAINT),
            }
        };
        f.p.text(&hint, r(PAD, y, w - 2.0 * PAD, 18.0), 12.0, Weight::Regular, c, Align::Left);
        y += 18.0 + PAD;
        f.p.stroke(r(0.0, 0.0, w, y.max(h)), 8.0, white(0.1), 1.0);
        y
    }

    fn click(&mut self, id: &str, cx: &mut Cx) {
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        match verb {
            "close" => cx.close = true,
            "at" => {
                if let Ok(t) = rest.parse::<Stamp>() {
                    self.apply(t, cx);
                }
            }
            "go" => self.confirm(cx),
            _ => {}
        }
    }

    fn key(&mut self, vk: VIRTUAL_KEY, cx: &mut Cx) -> bool {
        if vk == VK_RETURN {
            self.confirm(cx);
            return true;
        }
        let hwnd = cx.hwnd;
        let handled = self.edit.on_key(vk, hwnd) != Key::NotHandled;
        if handled {
            self.error = None;
        }
        handled
    }

    fn char(&mut self, unit: u16, _cx: &mut Cx) -> bool {
        if unit < 0x20 {
            return false;
        }
        self.error = None;
        self.edit.on_char(unit)
    }

    fn drag_at(&self, _x: f32, y: f32) -> bool {
        y < PAD + 44.0
    }

    fn close_on_blur(&self) -> bool {
        true
    }
}
