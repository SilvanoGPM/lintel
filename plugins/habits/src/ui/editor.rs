//! Editor de um hábito (novo ou existente). Nada é gravado até "Salvar".

use std::collections::HashMap;

use island_ui::textedit::{Key, TextEdit};
use windows::Win32::Foundation::COLORREF;
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_RETURN, VK_SHIFT, VK_TAB};

use super::gfx::{hex, r, white, Align, Weight};
use super::widgets::{Btn, Frame, DIM, FAINT, RED, TEXT};
use super::{menu, pick_path, Cx};
use crate::model::{hhmm, parse_hhmm, Habit, Link, LinkKind, Reminder, Sound, COLORS, WEEKDAYS_SHORT};
use crate::{launch, sound, Env};

pub const EMOJIS: [&str; 32] = [
    "✅", "💧", "🏋️", "🏃", "🚶", "🧘", "📚", "📖", "✍️", "🧠", "💤", "🛏️", "🥗", "🍎", "🍫", "☕", "🚭", "💊", "🦷", "🧴", "🧹", "🪴", "🎸", "🎨",
    "💻", "🌎", "🎯", "💰", "📵", "🙏", "❤️", "⭐",
];

pub enum Next {
    Stay,
    Saved(String),
    Cancel,
}

pub struct Editor {
    draft: Habit,
    is_new: bool,
    fields: HashMap<String, TextEdit>,
    focus: Option<String>,
    error: Option<String>,
    /// Seletor de apps do menu Iniciar aberto (a lista, lida uma vez).
    apps: Option<Vec<(String, String)>>,
}

impl Editor {
    pub fn new(env: &Env, id: Option<&str>, name: &str) -> Editor {
        let (_, today) = env.now();
        let existing = id.and_then(|id| env.store().habit(id).cloned());
        let is_new = existing.is_none();
        let mut draft = existing.unwrap_or_else(|| {
            let mut h = Habit::new(name, today);
            h.icon = EMOJIS[0].into();
            // Cor que ainda não está em uso, se houver.
            let used: Vec<String> = env.store().active().map(|h| h.color.clone()).collect();
            h.color = COLORS.iter().find(|c| !used.contains(&c.to_string())).unwrap_or(&COLORS[0]).to_string();
            h
        });
        if is_new && draft.reminders.is_empty() {
            draft.reminders.push(Reminder { time: 9 * 60, sound: Sound::Default });
        }
        let mut e = Editor { draft, is_new, fields: HashMap::new(), focus: None, error: None, apps: None };
        e.sync_fields();
        if e.draft.name.is_empty() {
            e.focus = Some("field:name".into());
        }
        e
    }

    pub fn id(&self) -> Option<&str> {
        (!self.is_new).then_some(self.draft.id.as_str())
    }

    /// Recria os campos de texto a partir do rascunho (depois de adicionar/remover linhas).
    fn sync_fields(&mut self) {
        let mut f = HashMap::new();
        let keep = |k: &str, v: &str, old: &mut HashMap<String, TextEdit>| old.remove(k).unwrap_or_else(|| TextEdit::new(v));
        f.insert("field:name".into(), keep("field:name", &self.draft.name, &mut self.fields));
        f.insert("field:unit".into(), keep("field:unit", &self.draft.unit, &mut self.fields));
        // Emoji e cor livres: o campo mostra o atual quando não é um dos da grade.
        let custom_icon = if EMOJIS.contains(&self.draft.icon.as_str()) { "" } else { self.draft.icon.as_str() };
        f.insert("field:icon".into(), keep("field:icon", custom_icon, &mut self.fields));
        let custom_color = if COLORS.contains(&self.draft.color.as_str()) { "" } else { self.draft.color.as_str() };
        f.insert("field:color".into(), keep("field:color", custom_color, &mut self.fields));
        for (i, rem) in self.draft.reminders.iter().enumerate() {
            let k = format!("field:rt:{i}");
            f.insert(k.clone(), keep(&k, &hhmm(rem.time), &mut self.fields));
        }
        for (i, l) in self.draft.links.iter().enumerate() {
            let k = format!("field:lt:{i}");
            f.insert(k.clone(), keep(&k, &l.target, &mut self.fields));
            let k = format!("field:ll:{i}");
            f.insert(k.clone(), keep(&k, &l.label, &mut self.fields));
        }
        if self.apps.is_some() {
            f.insert("field:appq".into(), keep("field:appq", "", &mut self.fields));
        }
        self.fields = f;
    }

    /// Copia os campos de texto de volta para o rascunho (sem validar os horários).
    /// Emoji e cor digitados valem na hora (prévia e grade acompanham).
    fn live(&mut self) {
        let icon = self.fields.get("field:icon").map(|e| e.text.trim().to_string()).unwrap_or_default();
        if !icon.is_empty() {
            self.draft.icon = icon;
        }
        if let Some(c) = self.fields.get("field:color").and_then(|e| parse_color(&e.text)) {
            self.draft.color = c;
        }
    }

    fn pull_fields(&mut self) {
        self.live();
        let get = |k: &str| self.fields.get(k).map(|e| e.text.clone()).unwrap_or_default();
        self.draft.name = get("field:name");
        self.draft.unit = get("field:unit").trim().to_string();
        for i in 0..self.draft.links.len() {
            self.draft.links[i].target = get(&format!("field:lt:{i}")).trim().to_string();
            self.draft.links[i].label = get(&format!("field:ll:{i}")).trim().to_string();
        }
    }

    /// Esc: primeiro sai do campo; `false` = nenhum campo em foco (Esc cancela o editor).
    pub fn unfocus(&mut self) -> bool {
        if self.apps.take().is_some() {
            self.fields.remove("field:appq");
            self.focus = None;
            return true;
        }
        self.focus.take().is_some()
    }

    fn field(&mut self, f: &mut Frame, rc: super::gfx::R, key: &str, placeholder: &str) {
        let edit = self.fields.entry(key.to_string()).or_default().clone();
        f.field(rc, &edit, placeholder, key);
    }

    pub fn paint(&mut self, f: &mut Frame, env: &Env, x: f32, y0: f32, cw: f32) -> f32 {
        self.live();
        f.focus = self.focus.clone();
        let color = hex(&self.draft.color);
        let mut y = y0;
        let title = if self.is_new { "Novo hábito" } else { "Editar hábito" };
        f.p.text(title, r(x, y, cw - 260.0, 34.0), 26.0, Weight::Semibold, TEXT, Align::Left);
        f.button(r(x + cw - 230.0, y + 2.0, 110.0, 32.0), "Cancelar", None, Btn::Subtle, "cancel");
        f.button(r(x + cw - 110.0, y + 2.0, 110.0, 32.0), "Salvar", Some("E74E"), Btn::Accent, "save");
        y += 52.0;
        if let Some(err) = &self.error {
            let rc = r(x, y, cw, 36.0);
            f.p.fill(rc, 8.0, super::gfx::alpha(RED, 0.16));
            f.p.text(err, rc.inset(14.0, 0.0), 13.0, Weight::Regular, TEXT, Align::Left);
            y += 48.0;
        }
        let label = |f: &Frame, text: &str, y: f32| f.p.text(text, r(x + 20.0, y, 300.0, 18.0), 12.5, Weight::Semibold, DIM, Align::Left);

        // --- Básico.
        let cols = 16;
        let cell = 36.0;
        let grid_h = (EMOJIS.len() as f32 / cols as f32).ceil() * (cell + 4.0);
        let bh = 30.0 + 36.0 + 18.0 + 26.0 + grid_h + 4.0 + 44.0 + 18.0 + 26.0 + 34.0 + 20.0;
        let card = r(x, y, cw, bh);
        f.card(card);
        let mut cy = y + 18.0;
        label(f, "Nome", cy);
        cy += 24.0;
        self.field(f, r(x + 20.0, cy, (cw - 40.0).min(520.0), 34.0), "field:name", "Ex.: Academia, Beber água, Ler 20 páginas");
        // Prévia ao lado do nome.
        let px = x + 20.0 + (cw - 40.0).min(520.0) + 24.0;
        if px + 200.0 < x + cw {
            let mut preview = self.draft.clone();
            preview.name = self.fields.get("field:name").map(|e| e.text.clone()).unwrap_or_default();
            super::today::badge(f, &preview, px + 18.0, cy + 17.0, 18.0);
            let name = if preview.name.trim().is_empty() { "Seu hábito".to_string() } else { preview.name.clone() };
            f.p.text(&name, r(px + 46.0, cy, x + cw - px - 66.0, 34.0), 14.0, Weight::Semibold, TEXT, Align::Left);
        }
        cy += 52.0;
        label(f, "Ícone", cy);
        cy += 26.0;
        for (i, e) in EMOJIS.iter().enumerate() {
            let (col, row) = (i % cols, i / cols);
            let rc = r(x + 20.0 + col as f32 * (cell + 4.0), cy + row as f32 * (cell + 4.0), cell, cell);
            let id = format!("icon:{i}");
            let on = self.draft.icon == *e;
            if on {
                f.p.fill(rc, 8.0, super::gfx::alpha(color, 0.28));
                f.p.stroke(rc, 8.0, color, 1.5);
            } else if f.is_hover(&id) {
                f.p.fill(rc, 8.0, white(0.08));
            }
            f.p.icon(e, rc.cx(), rc.cy(), 17.0, TEXT);
            f.hit(rc, id);
        }
        cy += grid_h + 4.0;
        // Qualquer emoji: digitar, colar ou Win + . (o seletor de emojis do Windows).
        let custom = !EMOJIS.contains(&self.draft.icon.as_str());
        let slot = r(x + 20.0, cy, cell, cell);
        if custom {
            f.p.fill(slot, 8.0, super::gfx::alpha(color, 0.28));
            f.p.stroke(slot, 8.0, color, 1.5);
            f.p.icon(&self.draft.icon, slot.cx(), slot.cy(), 17.0, TEXT);
        } else {
            f.p.stroke(slot, 8.0, white(0.14), 1.0);
            f.p.icon("E710", slot.cx(), slot.cy(), 12.0, FAINT);
        }
        f.hit(slot, "field:icon");
        self.field(f, r(x + 20.0 + cell + 8.0, cy + 1.0, 200.0, 34.0), "field:icon", "Outro emoji");
        f.p.text(
            "Digite ou cole qualquer emoji. Win + . abre o seletor de emojis do Windows.",
            r(x + 20.0 + cell + 220.0, cy + 1.0, cw - cell - 260.0, 34.0),
            12.0,
            Weight::Regular,
            FAINT,
            Align::Left,
        );
        cy += 44.0 + 18.0;
        label(f, "Cor", cy);
        cy += 26.0;
        for (i, c) in COLORS.iter().enumerate() {
            let cxp = x + 20.0 + 15.0 + i as f32 * 38.0;
            let id = format!("color:{i}");
            let on = self.draft.color == *c;
            if on {
                f.p.ring_stroke(cxp, cy + 15.0, 15.0, white(0.9), 2.0);
            }
            f.p.circle(cxp, cy + 15.0, if f.is_hover(&id) || on { 12.0 } else { 11.0 }, hex(c));
            f.hit(r(cxp - 16.0, cy - 1.0, 32.0, 32.0), id);
        }
        // Qualquer cor: hexadecimal ou o seletor de cores do Windows.
        let mut hx = x + 20.0 + COLORS.len() as f32 * 38.0 + 14.0;
        let custom = !COLORS.contains(&self.draft.color.as_str());
        if custom {
            f.p.ring_stroke(hx + 15.0, cy + 15.0, 15.0, white(0.9), 2.0);
            f.p.circle(hx + 15.0, cy + 15.0, 12.0, color);
        } else {
            f.p.ring_stroke(hx + 15.0, cy + 15.0, 11.0, white(0.3), 1.5);
        }
        f.hit(r(hx - 1.0, cy - 1.0, 32.0, 32.0), "colorpick");
        f.tip(r(hx - 1.0, cy - 1.0, 32.0, 32.0), "Escolher qualquer cor");
        hx += 42.0;
        self.field(f, r(hx, cy - 2.0, 120.0, 34.0), "field:color", "#RRGGBB");
        f.button(r(hx + 128.0, cy - 2.0, 110.0, 34.0), "Escolher…", Some("E790"), Btn::Plain, "colorpick");
        let typed = self.fields.get("field:color").map(|e| e.text.trim().to_string()).unwrap_or_default();
        if !typed.is_empty() && parse_color(&typed).is_none() {
            f.p.text("Use #RRGGBB (ex.: #FF8800)", r(hx + 248.0, cy - 2.0, x + cw - hx - 268.0, 34.0), 12.0, Weight::Regular, RED, Align::Left);
        }
        y += bh + 16.0;

        // --- Quando.
        let qh = 18.0 + 26.0 + 34.0 + 22.0 + 26.0 + 34.0 + 22.0;
        let card = r(x, y, cw, qh);
        f.card(card);
        let mut cy = y + 18.0;
        label(f, "Dias da semana", cy);
        cy += 26.0;
        let mut dx = x + 20.0;
        for (i, d) in WEEKDAYS_SHORT.iter().enumerate() {
            f.chip(r(dx, cy, 52.0, 30.0), d, self.draft.days[i], color, &format!("day:{i}"));
            dx += 58.0;
        }
        dx += 16.0;
        for (label_text, id) in [("Todo dia", "preset:all"), ("Seg–Sex", "preset:week"), ("Fim de semana", "preset:weekend")] {
            let w = f.p.measure(label_text, 12.5, Weight::Regular) + 26.0;
            if dx + w > x + cw - 20.0 {
                break;
            }
            f.button(r(dx, cy, w, 30.0), label_text, None, Btn::Plain, id);
            dx += w + 4.0;
        }
        cy += 34.0 + 22.0;
        label(f, "Meta por dia", cy);
        cy += 26.0;
        f.icon_button(x + 20.0 + 17.0, cy + 17.0, 34.0, "E738", None, true, "target:-", "Menos");
        f.p.text(&self.draft.target.to_string(), r(x + 58.0, cy, 44.0, 34.0), 17.0, Weight::Semibold, TEXT, Align::Center);
        f.icon_button(x + 122.0, cy + 17.0, 34.0, "E710", None, true, "target:+", "Mais");
        self.field(f, r(x + 156.0, cy, 220.0, 34.0), "field:unit", "unidade (ex.: copos, páginas)");
        let hint = if self.draft.target > 1 {
            format!("Cada marcação soma 1; o dia fica completo com {}.", self.draft.target)
        } else {
            "Feito ou não feito, uma vez por dia.".to_string()
        };
        f.p.text(&hint, r(x + 392.0, cy, cw - 412.0, 34.0), 12.0, Weight::Regular, FAINT, Align::Left);
        y += qh + 16.0;

        // --- Lembretes.
        let n = self.draft.reminders.len();
        let rh = 18.0 + 28.0 + n as f32 * 44.0 + if n == 0 { 40.0 } else { 0.0 } + 36.0 + 18.0;
        let card = r(x, y, cw, rh);
        f.card(card);
        let mut cy = y + 18.0;
        label(f, "Lembretes na ilha", cy);
        f.p.text(
            "Na hora, a ilha desce com o hábito e os botões Feito, Adiar e Não vou fazer.",
            r(x + 180.0, cy, cw - 200.0, 18.0),
            12.0,
            Weight::Regular,
            FAINT,
            Align::Left,
        );
        cy += 28.0;
        let default_sound = env.cfg().default_sound;
        for i in 0..n {
            f.p.icon("E823", x + 32.0, cy + 17.0, 13.0, DIM);
            self.field(f, r(x + 50.0, cy, 84.0, 34.0), &format!("field:rt:{i}"), "HH:MM");
            let snd = &self.draft.reminders[i].sound;
            let snd_label = match snd {
                Sound::Default => format!("Som padrão ({})", sound::label(&default_sound)),
                s => sound::label(s),
            };
            f.button(r(x + 146.0, cy, 280.0, 34.0), &snd_label, Some("E767"), Btn::Subtle, &format!("sound:{i}"));
            f.icon_button(x + 446.0, cy + 17.0, 32.0, "E768", None, false, &format!("play:{i}"), "Ouvir");
            f.icon_button(x + 482.0, cy + 17.0, 32.0, "E74D", None, false, &format!("rdel:{i}"), "Remover lembrete");
            cy += 44.0;
        }
        if n == 0 {
            f.p.text("Sem lembretes: o hábito aparece na lista do dia, sem avisar.", r(x + 20.0, cy, cw - 40.0, 34.0), 12.5, Weight::Regular, FAINT, Align::Left);
            cy += 40.0;
        }
        f.button(r(x + 20.0, cy + 2.0, 180.0, 32.0), "Adicionar lembrete", Some("E710"), Btn::Plain, "radd");
        y += rh + 16.0;

        // --- Links.
        let n = self.draft.links.len();
        let picker_h = if self.apps.is_some() { 44.0 + 4.0 * 38.0 + 12.0 } else { 0.0 };
        let lh = 18.0 + 28.0 + n as f32 * 44.0 + 44.0 + picker_h + 36.0 + 18.0;
        let card = r(x, y, cw, lh);
        f.card(card);
        let mut cy = y + 18.0;
        label(f, "Abrir ao clicar", cy);
        f.p.text("Sites, programas, apps ou pastas ligados ao hábito.", r(x + 150.0, cy, cw - 170.0, 18.0), 12.0, Weight::Regular, FAINT, Align::Left);
        cy += 28.0;
        for i in 0..n {
            let kind = self.draft.links[i].kind;
            let app = self.draft.links[i].target.starts_with("shell:AppsFolder");
            let (glyph, ph) = match kind {
                LinkKind::Url => ("E774", "https://…"),
                LinkKind::Program if app => ("E71D", "App do menu Iniciar"),
                LinkKind::Program => ("ECAA", "Caminho do programa"),
                LinkKind::Folder => ("E8B7", "Caminho da pasta"),
            };
            f.p.icon(glyph, x + 32.0, cy + 17.0, 13.0, DIM);
            let tw = (cw - 40.0 - 30.0 - 200.0 - 50.0).max(200.0);
            self.field(f, r(x + 50.0, cy, tw, 34.0), &format!("field:lt:{i}"), ph);
            self.field(f, r(x + 58.0 + tw, cy, 190.0, 34.0), &format!("field:ll:{i}"), "Nome (opcional)");
            f.icon_button(x + 58.0 + tw + 214.0, cy + 17.0, 32.0, "E74D", None, false, &format!("ldel:{i}"), "Remover");
            cy += 44.0;
        }
        let mut bx = x + 20.0;
        for (text, glyph, id) in [
            ("Site", "E774", "ladd:url"),
            ("App do menu Iniciar…", "E71D", "ladd:app"),
            ("Programa…", "ECAA", "ladd:program"),
            ("Pasta…", "E8B7", "ladd:folder"),
        ] {
            let w = f.p.measure(text, 13.0, Weight::Regular) + 50.0;
            f.button(r(bx, cy + 2.0, w, 32.0), text, Some(glyph), Btn::Plain, id);
            bx += w + 6.0;
        }
        cy += 44.0;
        if self.apps.is_some() {
            self.field(f, r(x + 20.0, cy, 360.0, 34.0), "field:appq", "Buscar app (ex.: Spotify, Duolingo)");
            f.p.text("Enter escolhe o primeiro · Esc fecha", r(x + 396.0, cy, cw - 416.0, 34.0), 12.0, Weight::Regular, FAINT, Align::Left);
            cy += 44.0;
            let matches = self.app_matches();
            let colw = (cw - 40.0 - 8.0) / 2.0;
            if matches.is_empty() {
                f.p.text("Nenhum app com esse nome.", r(x + 20.0, cy, cw - 40.0, 34.0), 12.5, Weight::Regular, FAINT, Align::Left);
            }
            for (k, (name, _)) in matches.iter().enumerate() {
                let (col, row) = (k % 2, k / 2);
                let rc = r(x + 20.0 + col as f32 * (colw + 8.0), cy + row as f32 * 38.0, colw, 34.0);
                f.button(rc, name, Some("E71D"), Btn::Subtle, &format!("app:{k}"));
            }
            cy += 4.0 * 38.0 + 12.0;
        }
        f.toggle(x + 20.0, cy + 8.0, self.draft.open_links_on_click, "openlinks");
        f.p.text(
            "Clicar no lembrete da ilha abre os links (senão, abre a lista do dia)",
            r(x + 72.0, cy, cw - 92.0, 36.0),
            13.0,
            Weight::Regular,
            TEXT,
            Align::Left,
        );
        y += lh + 20.0;

        f.button(r(x + cw - 230.0, y, 110.0, 34.0), "Cancelar", None, Btn::Subtle, "cancel");
        f.button(r(x + cw - 110.0, y, 110.0, 34.0), "Salvar", Some("E74E"), Btn::Accent, "save");
        y += 34.0;
        y - y0
    }

    pub fn click(&mut self, id: &str, cx: &mut Cx) -> Next {
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        let idx = rest.parse::<usize>().unwrap_or(usize::MAX);
        if verb != "field" {
            self.focus = None;
        }
        match verb {
            "field" => self.focus = Some(id.to_string()),
            "save" => return self.save(cx),
            "cancel" => return Next::Cancel,
            "icon" => {
                if let Some(e) = EMOJIS.get(idx) {
                    self.draft.icon = e.to_string();
                    if let Some(f) = self.fields.get_mut("field:icon") {
                        f.set("");
                    }
                }
            }
            "color" => {
                if let Some(c) = COLORS.get(idx) {
                    self.draft.color = c.to_string();
                    if let Some(f) = self.fields.get_mut("field:color") {
                        f.set("");
                    }
                }
            }
            "colorpick" => {
                if let Some(c) = choose_color(cx.hwnd, &self.draft.color) {
                    self.draft.color = c.clone();
                    if let Some(f) = self.fields.get_mut("field:color") {
                        f.set(&c);
                    }
                }
            }
            "day" => {
                if idx < 7 {
                    self.draft.days[idx] = !self.draft.days[idx];
                }
            }
            "preset" => {
                self.draft.days = match rest {
                    "week" => [true, true, true, true, true, false, false],
                    "weekend" => [false, false, false, false, false, true, true],
                    _ => [true; 7],
                }
            }
            "target" => {
                self.draft.target = if rest == "+" { (self.draft.target + 1).min(99) } else { self.draft.target.saturating_sub(1).max(1) };
            }
            "radd" => {
                self.read_times();
                let next = self.draft.reminders.iter().map(|r| r.time).max().map_or(9 * 60, |t| (t + 4 * 60).min(23 * 60));
                self.draft.reminders.push(Reminder { time: next, sound: Sound::Default });
                self.sync_fields();
                let k = format!("field:rt:{}", self.draft.reminders.len() - 1);
                if let Some(e) = self.fields.get_mut(&k) {
                    e.select_all();
                }
                self.focus = Some(k);
            }
            "rdel" => {
                if idx < self.draft.reminders.len() {
                    self.read_times();
                    self.draft.reminders.remove(idx);
                    // Os campos de horário são por posição: recria todos.
                    self.fields.retain(|k, _| !k.starts_with("field:rt:"));
                    self.sync_fields();
                }
            }
            "sound" => self.pick_sound(idx, cx),
            "play" => {
                if let Some(rem) = self.draft.reminders.get(idx) {
                    sound::play(&rem.sound, &cx.env.cfg().default_sound);
                }
            }
            "ladd" => {
                self.pull_fields();
                if rest == "app" {
                    if self.apps.is_none() {
                        self.apps = Some(launch::start_menu_apps());
                        self.sync_fields();
                    }
                    self.focus = Some("field:appq".into());
                    return Next::Stay;
                }
                let kind = match rest {
                    "program" => LinkKind::Program,
                    "folder" => LinkKind::Folder,
                    _ => LinkKind::Url,
                };
                let target = match kind {
                    LinkKind::Url => Some(String::new()),
                    LinkKind::Program => pick_path(cx.hwnd, false, Some("Programas e atalhos|*.exe;*.lnk;*.bat;*.cmd;*.url")),
                    LinkKind::Folder => pick_path(cx.hwnd, true, None),
                };
                if let Some(target) = target {
                    self.draft.links.push(Link { kind, target, label: String::new() });
                    self.sync_fields();
                    if kind == LinkKind::Url {
                        self.focus = Some(format!("field:lt:{}", self.draft.links.len() - 1));
                    }
                }
            }
            "app" => {
                if let Some((name, target)) = self.app_matches().get(idx).cloned() {
                    self.pull_fields();
                    self.draft.links.push(Link { kind: LinkKind::Program, target, label: name });
                    self.apps = None;
                    self.sync_fields();
                }
            }
            "ldel" => {
                if idx < self.draft.links.len() {
                    self.pull_fields();
                    self.draft.links.remove(idx);
                    self.fields.retain(|k, _| !k.starts_with("field:lt:") && !k.starts_with("field:ll:"));
                    self.sync_fields();
                }
            }
            "openlinks" => self.draft.open_links_on_click = !self.draft.open_links_on_click,
            _ => {}
        }
        Next::Stay
    }

    fn pick_sound(&mut self, idx: usize, cx: &mut Cx) {
        let Some(current) = self.draft.reminders.get(idx).map(|r| r.sound.clone()) else { return };
        let mark = |on: bool, s: String| if on { format!("✓ {s}") } else { s };
        let names = sound::system_sounds();
        let ids: Vec<String> = names.iter().map(|n| format!("sys:{n}")).collect();
        let mut items: Vec<(&str, String)> = vec![
            ("default", mark(current == Sound::Default, "Som padrão (das configurações do plugin)".into())),
            ("none", mark(current == Sound::None, "Sem som".into())),
            ("-", String::new()),
        ];
        for (id, name) in ids.iter().zip(&names) {
            items.push((id.as_str(), mark(current == Sound::System(name.clone()), name.clone())));
        }
        items.push(("-", String::new()));
        let file_label = match &current {
            Sound::File(p) => format!("✓ Arquivo: {}", sound::label(&Sound::File(p.clone()))),
            _ => "Escolher arquivo (.wav, .mp3)…".into(),
        };
        items.push(("file", file_label));
        let Some(choice) = menu(cx.hwnd, &items) else { return };
        let new = match choice.as_str() {
            "default" => Sound::Default,
            "none" => Sound::None,
            "file" => match pick_path(cx.hwnd, false, Some("Áudio|*.wav;*.mp3;*.wma")) {
                Some(p) => Sound::File(p),
                None => return,
            },
            other => match other.strip_prefix("sys:") {
                Some(n) => Sound::System(n.to_string()),
                None => return,
            },
        };
        sound::play(&new, &cx.env.cfg().default_sound);
        if let Some(r) = self.draft.reminders.get_mut(idx) {
            r.sound = new;
        }
    }

    /// Lê os horários digitados (os inválidos ficam como estavam).
    fn read_times(&mut self) {
        for i in 0..self.draft.reminders.len() {
            if let Some(t) = self.fields.get(&format!("field:rt:{i}")).and_then(|e| parse_hhmm(&e.text)) {
                self.draft.reminders[i].time = t;
            }
        }
    }

    fn save(&mut self, cx: &mut Cx) -> Next {
        self.pull_fields();
        let name = self.draft.name.trim().to_string();
        if name.is_empty() {
            self.error = Some("Dê um nome ao hábito.".into());
            self.focus = Some("field:name".into());
            return Next::Stay;
        }
        let typed = self.fields.get("field:color").map(|e| e.text.trim().to_string()).unwrap_or_default();
        if !typed.is_empty() && parse_color(&typed).is_none() {
            self.error = Some(format!("A cor \"{typed}\" não vale: use #RRGGBB (ex.: #FF8800)."));
            self.focus = Some("field:color".into());
            return Next::Stay;
        }
        if !self.draft.days.iter().any(|&d| d) {
            self.error = Some("Escolha pelo menos um dia da semana.".into());
            return Next::Stay;
        }
        for i in 0..self.draft.reminders.len() {
            let text = self.fields.get(&format!("field:rt:{i}")).map(|e| e.text.clone()).unwrap_or_default();
            match parse_hhmm(&text) {
                Some(t) => self.draft.reminders[i].time = t,
                None => {
                    self.error = Some(format!("O horário \"{}\" do {}º lembrete não vale: use HH:MM (ex.: 07:30).", text.trim(), i + 1));
                    self.focus = Some(format!("field:rt:{i}"));
                    return Next::Stay;
                }
            }
        }
        self.draft.name = name;
        let id = self.draft.id.clone();
        cx.env.store().upsert(self.draft.clone());
        cx.changed(Some(&id));
        Next::Saved(id)
    }

    pub fn key(&mut self, vk: VIRTUAL_KEY, cx: &mut Cx) -> bool {
        let Some(focus) = self.focus.clone() else { return false };
        if vk == VK_RETURN && focus == "field:appq" {
            return matches!(self.click("app:0", cx), Next::Stay);
        }
        if vk == VK_RETURN {
            // Enter sai do campo (salvar é no botão, para não gravar sem querer).
            self.read_times();
            self.focus = None;
            return true;
        }
        if vk == VK_TAB {
            // Próximo/anterior campo, na ordem da tela.
            let order = self.field_order();
            if let Some(i) = order.iter().position(|k| *k == focus) {
                let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let j = if back { (i + order.len() - 1) % order.len() } else { (i + 1) % order.len() };
                if let Some(e) = self.fields.get_mut(&order[j]) {
                    e.select_all();
                }
                self.focus = Some(order[j].clone());
            }
            return true;
        }
        let hwnd = cx.hwnd;
        self.fields.get_mut(&focus).is_some_and(|e| e.on_key(vk, hwnd) != Key::NotHandled)
    }

    pub fn char(&mut self, unit: u16, _cx: &mut Cx) -> bool {
        if unit < 0x20 {
            return false;
        }
        let Some(focus) = self.focus.clone() else { return false };
        self.fields.get_mut(&focus).is_some_and(|e| e.on_char(unit))
    }

    /// Até 8 apps que batem com a busca (todas as palavras no nome).
    fn app_matches(&self) -> Vec<(String, String)> {
        let Some(apps) = &self.apps else { return Vec::new() };
        let q = self.fields.get("field:appq").map(|e| e.text.to_lowercase()).unwrap_or_default();
        let words: Vec<&str> = q.split_whitespace().collect();
        apps.iter().filter(|(name, _)| {
            let n = name.to_lowercase();
            words.iter().all(|w| n.contains(w))
        })
        .take(8)
        .cloned()
        .collect()
    }

    fn field_order(&self) -> Vec<String> {
        let mut v = vec!["field:name".to_string(), "field:icon".to_string(), "field:color".to_string(), "field:unit".to_string()];
        v.extend((0..self.draft.reminders.len()).map(|i| format!("field:rt:{i}")));
        for i in 0..self.draft.links.len() {
            v.push(format!("field:lt:{i}"));
            v.push(format!("field:ll:{i}"));
        }
        v
    }
}

/// "#abc", "abc", "#aabbcc" ou "aabbcc" → "#AABBCC".
pub fn parse_color(text: &str) -> Option<String> {
    let t = text.trim().trim_start_matches('#');
    if !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let full: String = match t.len() {
        3 => t.chars().flat_map(|c| [c, c]).collect(),
        6 => t.to_string(),
        _ => return None,
    };
    Some(format!("#{}", full.to_uppercase()))
}

/// O seletor de cores do Windows, começando na cor atual.
fn choose_color(owner: windows::Win32::Foundation::HWND, current: &str) -> Option<String> {
    static CUSTOM: std::sync::Mutex<[u32; 16]> = std::sync::Mutex::new([0x00FF_FFFF; 16]);
    let c = super::gfx::hex(current);
    let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let initial = to(c.r) | to(c.g) << 8 | to(c.b) << 16;
    let mut custom = CUSTOM.lock().ok()?;
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(initial),
        lpCustColors: custom.as_mut_ptr() as *mut COLORREF,
        Flags: CC_FULLOPEN | CC_RGBINIT | CC_ANYCOLOR,
        ..Default::default()
    };
    if !unsafe { ChooseColorW(&mut cc) }.as_bool() {
        return None;
    }
    let v = cc.rgbResult.0;
    Some(format!("#{:02X}{:02X}{:02X}", v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF))
}

#[cfg(test)]
mod tests {
    use super::parse_color;

    #[test]
    fn cores_em_hexadecimal() {
        assert_eq!(parse_color("#ff8800"), Some("#FF8800".into()));
        assert_eq!(parse_color("f80"), Some("#FF8800".into()));
        assert_eq!(parse_color(" #1C1C1E "), Some("#1C1C1E".into()));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("verde"), None);
    }
}
