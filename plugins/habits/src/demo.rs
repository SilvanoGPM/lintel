//! Dados de demonstração (`ISLAND_HABITS_DEMO=1`, só com a pasta vazia): ~5 meses de
//! histórico para conferir os gráficos.

use crate::model::{Date, Entry, Habit, Link, LinkKind, Mark, Reminder, Sound, Store, COLORS};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub fn seed(store: &mut Store, today: Date, now_min: u32) {
    let start = today.add(-150);
    let r = |t: u32| Reminder { time: t, sound: Sound::Default };
    let mk = |name: &str, icon: &str, color: usize, days: [bool; 7], target: u32, unit: &str, rem: Vec<Reminder>, created: Date| Habit {
        icon: icon.into(),
        color: COLORS[color].into(),
        days,
        target,
        unit: unit.into(),
        reminders: rem,
        ..Habit::new(name, created)
    };
    let weekdays = [true, true, true, true, true, false, false];
    let mut habits = vec![
        mk("Academia", "🏋️", 3, weekdays, 1, "", vec![r(18 * 60 + 30)], start),
        mk("Beber água", "💧", 5, [true; 7], 3, "copos", vec![r(12 * 60), r(16 * 60), r(20 * 60)], start),
        mk("Ler 20 páginas", "📚", 1, [true; 7], 1, "", vec![r(22 * 60)], start.add(20)),
        mk("Meditar", "🧘", 4, [true; 7], 1, "", vec![r(7 * 60 + 30)], start.add(45)),
        mk("Inglês (Duolingo)", "🌎", 0, weekdays, 1, "", vec![r(13 * 60)], start.add(10)),
        mk("Sem açúcar", "🍫", 2, [true; 7], 1, "", vec![], start.add(90)),
    ];
    habits[4].links = vec![Link { kind: LinkKind::Url, target: "https://www.duolingo.com/learn".into(), label: "Duolingo".into() }];
    for (i, h) in habits.iter_mut().enumerate() {
        h.order = i as i32;
    }
    // Probabilidade base, quanto melhora com o tempo e quanto cai no fim de semana.
    let profile = [(0.55, 0.30, 0.0), (0.50, 0.15, 0.2), (0.45, 0.25, 0.1), (0.30, 0.10, 0.1), (0.75, 0.15, 0.0), (0.60, 0.20, 0.3)];
    let reasons = ["Sem tempo", "Cansado", "Esqueci", "Sem tempo", "Viagem", "Doente"];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for (h, &(base, gain, weekend)) in habits.iter().zip(&profile) {
        let mut d = h.created;
        while d <= today {
            if !h.scheduled(d) {
                d = d.add(1);
                continue;
            }
            let t = (d.0 - h.created.0) as f32 / (today.0 - h.created.0).max(1) as f32;
            let mut p: f32 = base + gain * t;
            if d.weekday() >= 5 {
                p -= weekend;
            }
            let roll = rng.next();
            let base_min = h.first_time().unwrap_or(9 * 60);
            let mut e = Entry::default();
            if d == today {
                // Hoje: só o que já passou da hora.
                for rem in &h.reminders {
                    if rem.time + 10 <= now_min && rng.next() < 0.7 {
                        e.count += 1;
                        e.marks.push(rem.time + (rng.next() * 25.0) as u32);
                    }
                }
            } else if roll < p {
                e.count = h.target;
                for k in 0..h.target {
                    let at = h.reminders.get(k as usize).map_or(base_min, |r| r.time);
                    e.marks.push((at as f32 + rng.next() * 50.0 - 15.0).clamp(0.0, 1439.0) as u32);
                }
            } else if roll < p + 0.06 {
                e.mark = Some(Mark::Skipped);
            } else if h.target > 1 && roll < p + 0.25 {
                e.count = 1 + (rng.next() * (h.target - 1) as f32) as u32;
                e.marks = (0..e.count).map(|k| h.reminders[k as usize].time + 5).collect();
            } else if roll < p + 0.30 {
                e.mark = Some(Mark::Failed);
                e.reason = Some(reasons[(rng.next() * reasons.len() as f32) as usize % reasons.len()].to_string());
            }
            if !e.is_empty() {
                store.log.entry(d).or_default().insert(h.id.clone(), e);
            }
            d = d.add(1);
        }
    }
    store.habits = habits;
    store.sort();
    store.save_habits();
    store.save_log();
}
