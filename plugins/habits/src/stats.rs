//! Estatísticas dos hábitos (funções puras sobre o registro).
//!
//! Regras (como no Loop e no Streaks):
//! - só contam dias agendados, a partir da criação do hábito;
//! - "pulado" não conta nem quebra a sequência;
//! - parcial vale `feitas / meta`;
//! - dia agendado já passado sem registro conta como "não feito";
//! - hoje, ainda em aberto, fica fora das taxas (só entra quando termina).

use std::collections::HashMap;

use crate::model::{Date, Entry, Habit, Log, Mark};

/// Como ficou um dia de um hábito.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Day {
    /// Não agendado (ou antes de o hábito existir, ou no futuro).
    Off,
    Skipped,
    /// Dia fechado: 0.0 (não fez) … 1.0 (bateu a meta).
    Value(f32),
    /// Hoje, ainda em aberto, com o que já fez.
    Open(f32),
}

impl Day {
    /// Valor que entra nas taxas.
    pub fn counted(self) -> Option<f32> {
        match self {
            Day::Value(v) => Some(v),
            _ => None,
        }
    }
}

pub fn entry<'a>(log: &'a Log, d: Date, id: &str) -> Option<&'a Entry> {
    log.get(&d).and_then(|m| m.get(id))
}

pub fn day(h: &Habit, log: &Log, d: Date, today: Date) -> Day {
    if d > today || d < h.created || !h.days[d.weekday()] {
        return Day::Off;
    }
    let target = h.target.max(1) as f32;
    let e = entry(log, d, &h.id);
    let value = e.map_or(0.0, |e| (e.count as f32 / target).min(1.0));
    match e.and_then(|e| e.mark) {
        _ if value >= 1.0 => Day::Value(1.0),
        Some(Mark::Skipped) => Day::Skipped,
        Some(Mark::Failed) => Day::Value(value),
        None if d == today => Day::Open(value),
        None => Day::Value(value),
    }
}

/// Fração alfa da força: 0,5^(1/13) por dia agendado → 80% depois de ~30 dias perfeitos.
pub fn alpha() -> f32 {
    1.0 - 0.5f32.powf(1.0 / 13.0)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HabitStats {
    pub rate_all: Option<f32>,
    pub rate7: Option<f32>,
    pub rate30: Option<f32>,
    pub rate90: Option<f32>,
    pub streak: u32,
    pub best: u32,
    /// 0..1.
    pub strength: f32,
    /// Dias completos.
    pub done: u32,
    /// Dias que contaram (agendados, fechados, não pulados).
    pub counted: u32,
    pub skipped: u32,
    pub failed: u32,
}

/// Taxa média dos dias que contam entre `from` e `to` (inclusive).
pub fn rate(h: &Habit, log: &Log, from: Date, to: Date, today: Date) -> Option<f32> {
    let (mut sum, mut n) = (0.0, 0u32);
    let mut d = from.max(h.created);
    while d <= to {
        if let Some(v) = day(h, log, d, today).counted() {
            sum += v;
            n += 1;
        }
        d = d.add(1);
    }
    (n > 0).then(|| sum / n as f32)
}

pub fn habit_stats(h: &Habit, log: &Log, today: Date) -> HabitStats {
    let mut s = HabitStats::default();
    let a = alpha();
    let (mut run, mut sum) = (0u32, 0.0f32);
    let mut d = h.created;
    while d <= today {
        match day(h, log, d, today) {
            Day::Value(v) => {
                s.counted += 1;
                sum += v;
                s.strength = s.strength * (1.0 - a) + a * v;
                if v >= 1.0 {
                    s.done += 1;
                    run += 1;
                    s.best = s.best.max(run);
                } else {
                    run = 0;
                    s.failed += 1;
                }
            }
            Day::Skipped => s.skipped += 1,
            Day::Off | Day::Open(_) => {}
        }
        d = d.add(1);
    }
    // Hoje em aberto não quebra a sequência (ainda dá tempo).
    s.streak = run;
    s.rate_all = (s.counted > 0).then(|| sum / s.counted as f32);
    s.rate7 = rate(h, log, today.add(-6), today, today);
    s.rate30 = rate(h, log, today.add(-29), today, today);
    s.rate90 = rate(h, log, today.add(-89), today, today);
    s
}

/// Força dia a dia nos últimos `days` (para a linha).
pub fn strength_series(h: &Habit, log: &Log, today: Date, days: i32) -> Vec<(Date, f32)> {
    let a = alpha();
    let first = today.add(-(days - 1));
    let mut s = 0.0f32;
    let mut out = Vec::new();
    let mut d = h.created.min(first);
    while d <= today {
        if let Day::Value(v) = day(h, log, d, today) {
            s = s * (1.0 - a) + a * v;
        }
        if d >= first {
            out.push((d, s));
        }
        d = d.add(1);
    }
    out
}

/// Taxa por dia da semana (segunda..domingo).
pub fn weekday_rates(h: &Habit, log: &Log, today: Date) -> [Option<f32>; 7] {
    let mut sum = [0.0f32; 7];
    let mut n = [0u32; 7];
    let mut d = h.created;
    while d <= today {
        if let Some(v) = day(h, log, d, today).counted() {
            sum[d.weekday()] += v;
            n[d.weekday()] += 1;
        }
        d = d.add(1);
    }
    std::array::from_fn(|i| (n[i] > 0).then(|| sum[i] / n[i] as f32))
}

/// Quantas marcações em cada hora do dia.
pub fn hour_histogram(h: &Habit, log: &Log) -> [u32; 24] {
    let mut out = [0u32; 24];
    for map in log.values() {
        if let Some(e) = map.get(&h.id) {
            for &m in &e.marks {
                out[(m / 60 % 24) as usize] += 1;
            }
        }
    }
    out
}

/// Taxa de cada um dos últimos `n` meses (mais antigo primeiro): (ano, mês, taxa).
pub fn month_rates(h: &Habit, log: &Log, today: Date, n: u32) -> Vec<(i32, u32, Option<f32>)> {
    let (mut y, mut m, _) = today.ymd();
    let mut months = Vec::new();
    for _ in 0..n {
        months.push((y, m));
        if m == 1 {
            y -= 1;
            m = 12;
        } else {
            m -= 1;
        }
    }
    months.reverse();
    months
        .into_iter()
        .map(|(y, m)| {
            let from = Date::from_ymd(y, m, 1);
            let next = if m == 12 { Date::from_ymd(y + 1, 1, 1) } else { Date::from_ymd(y, m + 1, 1) };
            (y, m, rate(h, log, from, next.add(-1), today))
        })
        .collect()
}

/// Dias não feitos (fechados com valor < 1), do mais recente: (dia, feitas, motivo).
pub fn failures(h: &Habit, log: &Log, today: Date, limit: usize) -> Vec<(Date, u32, Option<String>)> {
    let mut out = Vec::new();
    let mut d = today;
    while d >= h.created && out.len() < limit {
        if let Day::Value(v) = day(h, log, d, today) {
            if v < 1.0 {
                let e = entry(log, d, &h.id);
                out.push((d, e.map_or(0, |e| e.count), e.and_then(|e| e.reason.clone())));
            }
        }
        d = d.add(-1);
    }
    out
}

/// Fração do dia entre todos os hábitos (heatmap geral). `None` = nada agendado.
pub fn day_fraction(habits: &[&Habit], log: &Log, d: Date, today: Date) -> Option<f32> {
    let (mut sum, mut n) = (0.0, 0u32);
    for h in habits {
        match day(h, log, d, today) {
            Day::Value(v) | Day::Open(v) => {
                sum += v;
                n += 1;
            }
            _ => {}
        }
    }
    (n > 0).then(|| sum / n as f32)
}

/// Taxa geral (todos os hábitos) entre duas datas.
pub fn overall_rate(habits: &[&Habit], log: &Log, from: Date, to: Date, today: Date) -> Option<f32> {
    let (mut sum, mut n) = (0.0, 0u32);
    for h in habits {
        let mut d = from.max(h.created);
        while d <= to {
            if let Some(v) = day(h, log, d, today).counted() {
                sum += v;
                n += 1;
            }
            d = d.add(1);
        }
    }
    (n > 0).then(|| sum / n as f32)
}

/// Taxa de cada uma das últimas `n` semanas (segunda a domingo), mais antiga primeiro.
pub fn week_rates(habits: &[&Habit], log: &Log, today: Date, n: i32) -> Vec<(Date, Option<f32>)> {
    let this = today.week_start();
    (0..n)
        .rev()
        .map(|k| {
            let from = this.add(-7 * k);
            (from, overall_rate(habits, log, from, from.add(6), today))
        })
        .collect()
}

/// Taxa geral por dia da semana.
pub fn overall_weekdays(habits: &[&Habit], log: &Log, today: Date, days: i32) -> [Option<f32>; 7] {
    let mut sum = [0.0f32; 7];
    let mut n = [0u32; 7];
    for h in habits {
        let mut d = today.add(-(days - 1)).max(h.created);
        while d <= today {
            if let Some(v) = day(h, log, d, today).counted() {
                sum[d.weekday()] += v;
                n[d.weekday()] += 1;
            }
            d = d.add(1);
        }
    }
    std::array::from_fn(|i| (n[i] > 0).then(|| sum[i] / n[i] as f32))
}

/// Motivos mais comuns desde `since` (sem diferenciar maiúsculas), mais frequentes primeiro.
pub fn reasons(habits: &[&Habit], log: &Log, since: Date) -> Vec<(String, u32)> {
    let mut count: HashMap<String, (String, u32)> = HashMap::new();
    for (d, map) in log.range(since..) {
        let _ = d;
        for h in habits {
            if let Some(reason) = map.get(&h.id).and_then(|e| e.reason.as_ref()) {
                let key = reason.trim().to_lowercase();
                if key.is_empty() {
                    continue;
                }
                count.entry(key).or_insert_with(|| (reason.trim().to_string(), 0)).1 += 1;
            }
        }
    }
    let mut out: Vec<(String, u32)> = count.into_values().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Entry;

    fn habit(created: Date) -> Habit {
        Habit::new("Teste", created)
    }

    fn done(log: &mut Log, d: Date, id: &str, count: u32) {
        log.entry(d).or_default().insert(id.into(), Entry { count, ..Default::default() });
    }

    fn mark(log: &mut Log, d: Date, id: &str, m: Mark, reason: Option<&str>) {
        log.entry(d).or_default().insert(id.into(), Entry { mark: Some(m), reason: reason.map(Into::into), ..Default::default() });
    }

    #[test]
    fn forca_chega_a_80_em_um_mes() {
        let start = Date::from_ymd(2026, 1, 1);
        let h = habit(start);
        let mut log = Log::new();
        for i in 0..30 {
            done(&mut log, start.add(i), &h.id, 1);
        }
        let s = habit_stats(&h, &log, start.add(29));
        assert!((s.strength - 0.80).abs() < 0.02, "força {}", s.strength);
        assert_eq!(s.streak, 30);
        assert_eq!(s.best, 30);
        assert_eq!(s.rate30, Some(1.0));
    }

    #[test]
    fn sequencia_ignora_pulados_e_dias_de_folga() {
        let start = Date::from_ymd(2026, 12, 7); // segunda
        let mut h = habit(start);
        h.days = [true, true, true, true, true, false, false]; // seg–sex
        let mut log = Log::new();
        for i in 0..5 {
            done(&mut log, start.add(i), &h.id, 1);
        }
        mark(&mut log, start.add(7), &h.id, Mark::Skipped, None); // segunda seguinte: pulou
        done(&mut log, start.add(8), &h.id, 1); // terça
        let today = start.add(9); // quarta, em aberto
        let s = habit_stats(&h, &log, today);
        assert_eq!(s.streak, 6);
        assert_eq!(s.skipped, 1);
        assert_eq!(s.counted, 6); // hoje fica de fora
        assert_eq!(day(&h, &log, start.add(5), today), Day::Off); // sábado
    }

    #[test]
    fn parcial_e_falha_quebram_a_sequencia() {
        let start = Date::from_ymd(2026, 12, 1);
        let mut h = habit(start);
        h.target = 3;
        let mut log = Log::new();
        done(&mut log, start, &h.id, 3);
        done(&mut log, start.add(1), &h.id, 2); // parcial
        done(&mut log, start.add(2), &h.id, 3);
        let today = start.add(3);
        let s = habit_stats(&h, &log, today);
        assert_eq!(day(&h, &log, start.add(1), today), Day::Value(2.0 / 3.0));
        assert_eq!(s.streak, 1);
        assert_eq!(s.best, 1);
        let r = s.rate_all.unwrap();
        assert!((r - (1.0 + 2.0 / 3.0 + 1.0) / 3.0).abs() < 1e-5);
    }

    #[test]
    fn dia_sem_registro_conta_como_nao_feito_mas_hoje_nao() {
        let start = Date::from_ymd(2026, 12, 1);
        let h = habit(start);
        let log = Log::new();
        let today = start.add(2);
        assert_eq!(day(&h, &log, start, today), Day::Value(0.0));
        assert_eq!(day(&h, &log, today, today), Day::Open(0.0));
        assert_eq!(day(&h, &log, start.add(-1), today), Day::Off); // antes de criar
        assert_eq!(habit_stats(&h, &log, today).counted, 2);
    }

    #[test]
    fn motivos_agrupados() {
        let start = Date::from_ymd(2026, 12, 1);
        let h = habit(start);
        let mut log = Log::new();
        mark(&mut log, start, &h.id, Mark::Failed, Some("Sem tempo"));
        mark(&mut log, start.add(1), &h.id, Mark::Failed, Some("sem tempo "));
        mark(&mut log, start.add(2), &h.id, Mark::Failed, Some("Doente"));
        let r = reasons(&[&h], &log, start);
        assert_eq!(r[0], ("Sem tempo".to_string(), 2));
        assert_eq!(r.len(), 2);
        assert_eq!(failures(&h, &log, start.add(3), 10).len(), 3);
    }

    #[test]
    fn por_dia_da_semana_e_mes() {
        let start = Date::from_ymd(2026, 11, 2); // segunda
        let h = habit(start);
        let mut log = Log::new();
        let mut d = start;
        while d < start.add(28) {
            if d.weekday() == 0 {
                done(&mut log, d, &h.id, 1);
            }
            d = d.add(1);
        }
        let w = weekday_rates(&h, &log, start.add(27));
        assert_eq!(w[0], Some(1.0));
        assert_eq!(w[1], Some(0.0));
        let m = month_rates(&h, &log, start.add(27), 2);
        assert_eq!(m.len(), 2);
        assert_eq!(m[1].0, 2026);
        assert_eq!(m[1].1, 11);
    }
}
