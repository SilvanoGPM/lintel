//! Avisos de energia: carregador conectado/desconectado, bateria fraca, crítica e carregada.
//! Uma leitura leve (`GetSystemPowerStatus`) a cada poucos segundos, mesmo com a ilha
//! escondida, alimenta uma máquina de estados que decide quando avisar.

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Power {
    /// 0..=100.
    pub percent: u8,
    pub plugged: bool,
    /// Segundos restantes estimados pelo Windows (só fora da tomada).
    pub remaining_s: Option<u32>,
}

/// Leitura atual; `None` sem bateria (desktop). `ISLAND_FAKE_BATTERY` aponta para um
/// arquivo "percentual,tomada" (ex.: "15,0") para testar sem mexer no carregador.
pub fn read() -> Option<Power> {
    if let Ok(path) = std::env::var("ISLAND_FAKE_BATTERY") {
        let text = std::fs::read_to_string(path).ok()?;
        let mut parts = text.trim().split(',');
        let percent = parts.next()?.trim().parse().ok()?;
        let plugged = parts.next()?.trim() == "1";
        return Some(Power { percent, plugged, remaining_s: (!plugged).then_some(percent as u32 * 216) });
    }
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    // 128 = sem bateria; 255 = desconhecido.
    if s.BatteryFlag == 128 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some(Power {
        percent: s.BatteryLifePercent,
        plugged: s.ACLineStatus == 1,
        remaining_s: (s.BatteryLifeTime != u32::MAX && s.ACLineStatus != 1).then_some(s.BatteryLifeTime),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rules {
    pub charger: bool,
    pub low: Option<u8>,
    pub critical: Option<u8>,
    pub full: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plugged,
    Unplugged,
    Low,
    Critical,
    Full,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub kind: Kind,
    pub percent: u8,
    pub remaining_s: Option<u32>,
}

/// Margem para "rearmar" um aviso de nível (evita repetir com a bateria oscilando 19/20%).
const HYSTERESIS: u8 = 3;

#[derive(Default)]
pub struct Watch {
    last: Option<Power>,
    low_fired: bool,
    critical_fired: bool,
    full_fired: bool,
}

impl Watch {
    /// Nova leitura → avisos a mostrar (no máximo um).
    pub fn update(&mut self, now: Power, rules: &Rules) -> Option<Notice> {
        let first = self.last.is_none();
        let changed_plug = self.last.is_some_and(|l| l.plugged != now.plugged);
        self.last = Some(now);
        let notice = |kind| Some(Notice { kind, percent: now.percent, remaining_s: now.remaining_s });

        if now.plugged {
            // Na tomada, os avisos de nível rearmam; o de "carregada" vale até sair dela.
            self.low_fired = false;
            self.critical_fired = false;
        } else {
            self.full_fired = false;
            if let Some(c) = rules.critical {
                if now.percent > c + HYSTERESIS {
                    self.critical_fired = false;
                }
            }
            if let Some(l) = rules.low {
                if now.percent > l + HYSTERESIS {
                    self.low_fired = false;
                }
            }
        }

        if changed_plug && rules.charger {
            // Desconectar já com a bateria baixa: o aviso de nível sai junto, num só.
            if !now.plugged {
                if let Some(k) = self.level(now, rules) {
                    return notice(k);
                }
            }
            return notice(if now.plugged { Kind::Plugged } else { Kind::Unplugged });
        }
        if !now.plugged {
            if let Some(k) = self.level(now, rules) {
                return notice(k);
            }
        } else if rules.full && now.percent >= 100 && !self.full_fired {
            self.full_fired = true;
            // Ao abrir a ilha já cheia na tomada, não avisa.
            if !first {
                return notice(Kind::Full);
            }
        }
        None
    }

    fn level(&mut self, now: Power, rules: &Rules) -> Option<Kind> {
        if let Some(c) = rules.critical {
            if now.percent <= c && !self.critical_fired {
                self.critical_fired = true;
                self.low_fired = true;
                return Some(Kind::Critical);
            }
        }
        if let Some(l) = rules.low {
            if now.percent <= l && !self.low_fired {
                self.low_fired = true;
                return Some(Kind::Low);
            }
        }
        None
    }
}

/// "2 h 10 min restantes".
pub fn remaining_label(secs: u32) -> String {
    let m = secs / 60;
    match m {
        0 => "menos de 1 min restante".into(),
        m if m < 60 => format!("{m} min restantes"),
        m => format!("{} h {} min restantes", m / 60, m % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(percent: u8, plugged: bool) -> Power {
        Power { percent, plugged, remaining_s: None }
    }
    fn kinds(w: &mut Watch, rules: &Rules, seq: &[(u8, bool)]) -> Vec<Option<Kind>> {
        seq.iter().map(|&(pct, ac)| w.update(p(pct, ac), rules).map(|n| n.kind)).collect()
    }

    #[test]
    fn carregador_e_niveis() {
        let rules = Rules { charger: true, low: Some(20), critical: Some(10), full: true };
        let mut w = Watch::default();
        assert_eq!(
            kinds(&mut w, &rules, &[(50, true), (50, false), (21, false), (20, false), (19, false), (20, false), (11, false), (10, false), (9, false)]),
            [None, Some(Kind::Unplugged), None, Some(Kind::Low), None, None, None, Some(Kind::Critical), None]
        );
        // Na tomada: rearma os níveis; cheia avisa uma vez.
        assert_eq!(kinds(&mut w, &rules, &[(9, true), (99, true), (100, true), (100, true)]), [Some(Kind::Plugged), None, Some(Kind::Full), None]);
        // Tirar da tomada já baixa: um aviso só, o de nível.
        let mut w = Watch::default();
        assert_eq!(kinds(&mut w, &rules, &[(15, true), (15, false), (15, false)]), [None, Some(Kind::Low), None]);
    }

    #[test]
    fn histerese_e_inicio() {
        let rules = Rules { charger: false, low: Some(20), critical: None, full: true };
        let mut w = Watch::default();
        // Começar já cheia na tomada não avisa; começar baixa fora da tomada avisa.
        assert_eq!(kinds(&mut w, &rules, &[(100, true)]), [None]);
        let mut w = Watch::default();
        assert_eq!(
            kinds(&mut w, &rules, &[(18, false), (21, false), (19, false), (24, false), (20, false), (50, true), (50, false)]),
            [Some(Kind::Low), None, None, None, Some(Kind::Low), None, None]
        );
        assert_eq!(remaining_label(7800), "2 h 10 min restantes");
        assert_eq!(remaining_label(300), "5 min restantes");
    }
}
