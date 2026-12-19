//! Agenda dos lembretes (pura: recebe o instante e devolve o que avisar).
//!
//! A cada minuto o plugin chama [`tick`]: os lembretes cujo horário passou e que ainda não
//! foram avisados hoje viram [`Fire`]s. Um lembrete com mais de `grace` minutos de atraso (o
//! PC estava desligado ou suspenso) sai como "atrasado": o plugin junta os atrasados num único
//! alerta, em vez de despejar um por hábito.

use crate::model::{habit_day, parse_time_loose, stamp_of, stamp_in_day, Date, Habit, Log, Sound, Stamp, State};

/// Minutos de tolerância: até aqui o lembrete ainda é "na hora".
pub const GRACE_MIN: i64 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct Fire {
    pub habit: String,
    /// Horário do lembrete (minuto do dia) ou, num adiamento, o do último lembrete.
    pub time: u32,
    pub late: bool,
    pub snooze: bool,
    pub sound: Sound,
}

fn settled(h: &Habit, log: &Log, day: Date) -> bool {
    log.get(&day).and_then(|m| m.get(&h.id)).is_some_and(|e| e.count >= h.target.max(1) || e.mark.is_some())
}

/// Avança a agenda até `now`. Mexe em `state` (lembretes avisados, adiamentos vencidos); quem
/// chama grava o estado se a lista voltar não vazia ou se o dia mudou.
pub fn tick(habits: &[Habit], log: &Log, state: &mut State, now: Stamp, day_start: u32) -> Vec<Fire> {
    let day = habit_day(now, day_start);
    if state.fired_day != Some(day) {
        state.fired_day = Some(day);
        state.fired.clear();
        // Adiamentos de outro dia não valem mais.
        let start = stamp_in_day(day, day_start, day_start);
        state.snoozes.retain(|s| s.until >= start);
    }
    let mut out: Vec<Fire> = Vec::new();
    for h in habits.iter().filter(|h| h.scheduled(day)) {
        let done = settled(h, log, day);
        let snooze = state.snoozes.iter().position(|s| s.habit == h.id);
        let mut fire: Option<Fire> = None;
        for r in &h.reminders {
            let at = stamp_in_day(day, r.time, day_start);
            if at > now || state.fired.iter().any(|(id, t, _)| id == &h.id && *t == r.time) {
                continue;
            }
            state.fired.push((h.id.clone(), r.time, now));
            if done || snooze.is_some() {
                continue; // já resolvido, ou o adiamento avisa depois
            }
            let late = now - at > GRACE_MIN * 60;
            // Vários vencidos de uma vez (voltou da suspensão): fica o mais recente.
            fire = Some(Fire { habit: h.id.clone(), time: r.time, late, snooze: false, sound: r.sound.clone() });
        }
        if let Some(i) = snooze {
            if state.snoozes[i].until <= now {
                state.snoozes.remove(i);
                if !done {
                    let last = h.reminders.iter().filter(|r| stamp_in_day(day, r.time, day_start) <= now).last();
                    fire = Some(Fire {
                        habit: h.id.clone(),
                        time: last.map_or(crate::model::minute_of(now), |r| r.time),
                        late: false,
                        snooze: true,
                        sound: last.map_or(Sound::Default, |r| r.sound.clone()),
                    });
                }
            }
        }
        out.extend(fire);
    }
    out
}

/// Hábitos avisados hoje, ainda em aberto, sem adiamento, cujo alerta já saiu da ilha
/// (`alert_secs` depois do aviso; 0 = o alerta fica até responder).
pub fn ignored(habits: &[Habit], log: &Log, state: &State, now: Stamp, day_start: u32, alert_secs: i64) -> Vec<String> {
    if alert_secs <= 0 {
        return Vec::new();
    }
    let day = habit_day(now, day_start);
    if state.fired_day != Some(day) {
        return Vec::new();
    }
    habits
        .iter()
        .filter(|h| h.scheduled(day) && !settled(h, log, day))
        .filter(|h| !state.snoozes.iter().any(|s| s.habit == h.id))
        .filter(|h| state.fired.iter().any(|(id, _, at)| id == &h.id && now - at >= alert_secs))
        .map(|h| h.id.clone())
        .collect()
}

/// Próximo lembrete de hoje (minuto do dia), para mostrar "às 16:00".
pub fn next_reminder(h: &Habit, now: Stamp, day_start: u32) -> Option<u32> {
    let day = habit_day(now, day_start);
    h.reminders.iter().map(|r| r.time).filter(|&t| stamp_in_day(day, t, day_start) > now).min_by_key(|&t| stamp_in_day(day, t, day_start))
}

/// Horários sugeridos para adiar: as próximas meias horas (pelo menos 10 min à frente) e,
/// depois, horas cheias, sem passar do fim do dia dos hábitos.
pub fn snooze_slots(now: Stamp, day_start: u32, max: usize) -> Vec<Stamp> {
    let day = habit_day(now, day_start);
    let end = stamp_of(day.add(1), day_start);
    let half = 30 * 60;
    let mut t = (now + 10 * 60 + half - 1).div_euclid(half) * half;
    let mut out = Vec::new();
    while t < end && out.len() < max {
        out.push(t);
        // Primeiro de meia em meia hora; depois de hora em hora.
        t += if out.len() < max / 2 { half } else { 2 * half };
        if out.len() >= max / 2 && t.rem_euclid(3600) != 0 {
            t += half;
        }
    }
    out
}

/// Instante de um horário digitado para adiar (no dia dos hábitos de `now`).
pub fn snooze_target(text: &str, now: Stamp, day_start: u32) -> Result<Stamp, &'static str> {
    let minute = parse_time_loose(text).ok_or("Use um horário como 17:30, 1730 ou 17h.")?;
    let t = stamp_in_day(habit_day(now, day_start), minute, day_start);
    if t <= now {
        return Err("Esse horário já passou.");
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{stamp_of, Entry, Reminder, Snooze};

    const START: u32 = 4 * 60;

    #[test]
    fn horarios_para_adiar() {
        let d = Date::from_ymd(2026, 12, 19);
        let at = |h: u32, m: u32| stamp_of(d, h * 60 + m);
        // 16:05: meias horas a partir de 16:30, depois horas cheias.
        let s: Vec<u32> = snooze_slots(at(16, 5), START, 8).iter().map(|&t| crate::model::minute_of(t)).collect();
        assert_eq!(s, vec![16 * 60 + 30, 17 * 60, 17 * 60 + 30, 18 * 60, 19 * 60, 20 * 60, 21 * 60, 22 * 60]);
        // 16:25: 16:30 está a menos de 10 min.
        assert_eq!(crate::model::minute_of(snooze_slots(at(16, 25), START, 8)[0]), 17 * 60);
        // Perto do fim do dia (4h): para nas 03:30 da madrugada.
        let late = snooze_slots(stamp_of(d.add(1), 2 * 60 + 50), START, 8);
        assert_eq!(late.iter().map(|&t| crate::model::minute_of(t)).collect::<Vec<_>>(), vec![3 * 60, 3 * 60 + 30]);
        // Digitado.
        assert_eq!(snooze_target("17h", at(16, 5), START), Ok(at(17, 0)));
        assert_eq!(snooze_target("1:30", at(23, 0), START), Ok(stamp_of(d.add(1), 90)));
        assert!(snooze_target("15:00", at(16, 5), START).is_err());
        assert!(snooze_target("xx", at(16, 5), START).is_err());
    }

    fn water(day: Date) -> Habit {
        let mut h = Habit::new("Água", day.add(-10));
        h.target = 3;
        h.reminders = [12, 16, 20].iter().map(|&x| Reminder { time: x * 60, sound: Sound::Default }).collect();
        h
    }

    #[test]
    fn dispara_na_hora_uma_vez_so() {
        let d = Date::from_ymd(2026, 12, 19);
        let habits = vec![water(d)];
        let log = Log::new();
        let mut st = State::default();
        assert!(tick(&habits, &log, &mut st, stamp_of(d, 11 * 60 + 59), START).is_empty());
        let f = tick(&habits, &log, &mut st, stamp_of(d, 12 * 60), START);
        assert_eq!(f.len(), 1);
        assert!(!f[0].late);
        assert_eq!(f[0].time, 720);
        assert!(tick(&habits, &log, &mut st, stamp_of(d, 12 * 60 + 1), START).is_empty());
    }

    #[test]
    fn meta_batida_nao_avisa() {
        let d = Date::from_ymd(2026, 12, 19);
        let habits = vec![water(d)];
        let mut log = Log::new();
        log.entry(d).or_default().insert(habits[0].id.clone(), Entry { count: 3, ..Default::default() });
        let mut st = State::default();
        assert!(tick(&habits, &log, &mut st, stamp_of(d, 16 * 60), START).is_empty());
    }

    #[test]
    fn voltou_da_suspensao_avisa_um_atrasado_por_habito() {
        let d = Date::from_ymd(2026, 12, 19);
        let habits = vec![water(d)];
        let log = Log::new();
        let mut st = State::default();
        let f = tick(&habits, &log, &mut st, stamp_of(d, 17 * 60), START);
        assert_eq!(f.len(), 1);
        assert!(f[0].late);
        assert_eq!(f[0].time, 16 * 60);
        assert_eq!(st.fired.len(), 2);
    }

    #[test]
    fn adiar_avisa_de_novo_e_segura_o_proximo() {
        let d = Date::from_ymd(2026, 12, 19);
        let habits = vec![water(d)];
        let log = Log::new();
        let mut st = State::default();
        tick(&habits, &log, &mut st, stamp_of(d, 12 * 60), START);
        st.snoozes.push(Snooze { habit: habits[0].id.clone(), until: stamp_of(d, 12 * 60 + 10) });
        assert!(tick(&habits, &log, &mut st, stamp_of(d, 12 * 60 + 9), START).is_empty());
        let f = tick(&habits, &log, &mut st, stamp_of(d, 12 * 60 + 10), START);
        assert_eq!(f.len(), 1);
        assert!(f[0].snooze);
        assert!(st.snoozes.is_empty());
    }

    #[test]
    fn virada_do_dia_limpa_os_avisados() {
        let d = Date::from_ymd(2026, 12, 19);
        let mut h = Habit::new("Ler", d.add(-1));
        h.reminders = vec![Reminder { time: 30, sound: Sound::None }]; // 00:30 = madrugada
        let habits = vec![h];
        let log = Log::new();
        let mut st = State::default();
        // 23h do dia 19: o 00:30 deste dia dos hábitos ainda não chegou.
        assert!(tick(&habits, &log, &mut st, stamp_of(d, 23 * 60), START).is_empty());
        // 00:30 do dia 20 ainda é o dia 19 dos hábitos.
        let f = tick(&habits, &log, &mut st, stamp_of(d.add(1), 30), START);
        assert_eq!(f.len(), 1);
        assert_eq!(st.fired_day, Some(d));
        // 4h do dia 20: dia novo.
        tick(&habits, &log, &mut st, stamp_of(d.add(1), 4 * 60), START);
        assert_eq!(st.fired_day, Some(d.add(1)));
        assert!(st.fired.is_empty());
    }

    #[test]
    fn ignorados_depois_que_o_alerta_some() {
        let d = Date::from_ymd(2026, 12, 19);
        let habits = vec![water(d)];
        let log = Log::new();
        let mut st = State::default();
        tick(&habits, &log, &mut st, stamp_of(d, 12 * 60), START);
        assert!(ignored(&habits, &log, &st, stamp_of(d, 12 * 60) + 10, START, 30).is_empty());
        assert_eq!(ignored(&habits, &log, &st, stamp_of(d, 12 * 60) + 30, START, 30).len(), 1);
        assert_eq!(next_reminder(&habits[0], stamp_of(d, 12 * 60), START), Some(16 * 60));
    }
}
