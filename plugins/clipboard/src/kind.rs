//! O que um texto copiado é: cor, número, e-mail, link, caminho, telefone, JSON ou texto.
//! Decide o ícone (ou a amostra de cor), o rótulo na paleta e um detalhe útil no subtítulo
//! (a cor em outros formatos, o número em outras bases).

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// "#RRGGBBAA" e os outros formatos para o subtítulo.
    Color { hex: String, detail: String },
    Number { detail: String },
    Email,
    Url,
    Path,
    Phone,
    Json,
    Text,
}

impl Kind {
    pub fn tag(&self) -> &'static str {
        match self {
            Kind::Color { .. } => "Cor",
            Kind::Number { .. } => "Número",
            Kind::Email => "E-mail",
            Kind::Url => "Link",
            Kind::Path => "Caminho",
            Kind::Phone => "Telefone",
            Kind::Json => "JSON",
            Kind::Text => "Texto",
        }
    }
    /// Glifo (Segoe Fluent Icons) quando não há amostra de cor.
    pub fn glyph(&self) -> &'static str {
        match self {
            Kind::Color { .. } => "E790",
            Kind::Number { .. } => "E8EF",
            Kind::Email => "E715",
            Kind::Url => "E71B",
            Kind::Path => "E8B7",
            Kind::Phone => "E717",
            Kind::Json => "E943",
            Kind::Text => "E8C8",
        }
    }
}

pub fn classify(text: &str) -> Kind {
    let t = text.trim();
    if t.is_empty() {
        return Kind::Text;
    }
    let single_line = !t.contains('\n');
    if single_line && t.len() <= 64 {
        if let Some([r, g, b, a]) = parse_color(t) {
            return Kind::Color { hex: hex8([r, g, b, a]), detail: color_detail([r, g, b, a]) };
        }
        if let Some(detail) = number_detail(t) {
            return Kind::Number { detail };
        }
    }
    if single_line && !t.contains(char::is_whitespace) {
        if is_email(t) {
            return Kind::Email;
        }
        if is_url(t) {
            return Kind::Url;
        }
    }
    if single_line && is_path(t) {
        return Kind::Path;
    }
    if single_line && is_phone(t) {
        return Kind::Phone;
    }
    if (t.starts_with('{') && t.ends_with('}') || t.starts_with('[') && t.ends_with(']'))
        && serde_json::from_str::<serde_json::Value>(t).is_ok()
        && t.len() > 2
    {
        return Kind::Json;
    }
    Kind::Text
}

// --- Cores ------------------------------------------------------------------------------------

fn hex8([r, g, b, a]: [u8; 4]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
}

fn color_detail([r, g, b, a]: [u8; 4]) -> String {
    let (h, s, l) = rgb_to_hsl(r, g, b);
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X} · rgb({r}, {g}, {b}) · hsl({h}, {s}%, {l}%)")
    } else {
        let alpha = format!("{:.2}", a as f32 / 255.0).trim_end_matches('0').trim_end_matches('.').to_string();
        format!("#{r:02X}{g:02X}{b:02X}{a:02X} · rgba({r}, {g}, {b}, {alpha}) · hsla({h}, {s}%, {l}%, {alpha})")
    }
}

/// "#F53", "#FF5733", "#FF573380", "rgb(…)", "rgba(…)", "hsl(…)", "hsla(…)" ou um nome do CSS.
pub fn parse_color(t: &str) -> Option<[u8; 4]> {
    let lower = t.trim().to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix('#') {
        return parse_hex(hex);
    }
    let func = |name: &str| -> Option<Vec<String>> {
        let inner = lower.strip_prefix(name)?.trim_start().strip_prefix('(')?.strip_suffix(')')?;
        // Aceita vírgulas ("1, 2, 3") e a sintaxe nova ("1 2 3 / 50%").
        let parts: Vec<String> = inner.replace(['/', ','], " ").split_whitespace().map(str::to_string).collect();
        (3..=4).contains(&parts.len()).then_some(parts)
    };
    let alpha = |p: Option<&String>| -> Option<u8> {
        match p {
            None => Some(255),
            Some(v) => {
                let f = match v.strip_suffix('%') {
                    Some(pct) => pct.parse::<f32>().ok()? / 100.0,
                    None => v.parse::<f32>().ok()?,
                };
                (0.0..=1.0).contains(&f).then(|| (f * 255.0).round() as u8)
            }
        }
    };
    for name in ["rgba", "rgb"] {
        if let Some(p) = func(name) {
            let ch = |v: &str| -> Option<u8> {
                let f = match v.strip_suffix('%') {
                    Some(pct) => pct.parse::<f32>().ok()? * 2.55,
                    None => v.parse::<f32>().ok()?,
                };
                (0.0..=255.0).contains(&f).then(|| f.round() as u8)
            };
            return Some([ch(&p[0])?, ch(&p[1])?, ch(&p[2])?, alpha(p.get(3))?]);
        }
    }
    for name in ["hsla", "hsl"] {
        if let Some(p) = func(name) {
            let h: f32 = p[0].trim_end_matches("deg").parse().ok()?;
            let s: f32 = p[1].strip_suffix('%')?.parse().ok()?;
            let l: f32 = p[2].strip_suffix('%')?.parse().ok()?;
            if !(0.0..=100.0).contains(&s) || !(0.0..=100.0).contains(&l) {
                return None;
            }
            let (r, g, b) = hsl_to_rgb(h, s / 100.0, l / 100.0);
            return Some([r, g, b, alpha(p.get(3))?]);
        }
    }
    named(&lower).and_then(|hex| parse_hex(hex))
}

fn parse_hex(hex: &str) -> Option<[u8; 4]> {
    let nib = |c: char| c.to_digit(16).map(|d| d as u8);
    let chars: Vec<char> = hex.chars().collect();
    let v: Vec<u8> = match chars.len() {
        3 | 4 => chars.iter().map(|c| nib(*c).map(|d| d * 17)).collect::<Option<_>>()?,
        6 | 8 => chars.chunks(2).map(|p| Some(nib(p[0])? * 16 + nib(p[1])?)).collect::<Option<_>>()?,
        _ => return None,
    };
    Some([v[0], v[1], v[2], *v.get(3).unwrap_or(&255)])
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 360.0;
    if s == 0.0 {
        let v = (l * 255.0).round() as u8;
        return (v, v, v);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| {
        t = t.rem_euclid(1.0);
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v * 255.0).round() as u8
    };
    (hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0))
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (i32, i32, i32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    if max == min {
        return (0, 0, (l * 100.0).round() as i32);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    ((h * 60.0).round() as i32 % 360, (s * 100.0).round() as i32, (l * 100.0).round() as i32)
}

/// Cores com nome do CSS.
fn named(name: &str) -> Option<&'static str> {
    const NAMES: &[(&str, &str)] = &[
        ("aliceblue", "f0f8ff"), ("antiquewhite", "faebd7"), ("aqua", "00ffff"), ("aquamarine", "7fffd4"),
        ("azure", "f0ffff"), ("beige", "f5f5dc"), ("bisque", "ffe4c4"), ("black", "000000"),
        ("blanchedalmond", "ffebcd"), ("blue", "0000ff"), ("blueviolet", "8a2be2"), ("brown", "a52a2a"),
        ("burlywood", "deb887"), ("cadetblue", "5f9ea0"), ("chartreuse", "7fff00"), ("chocolate", "d2691e"),
        ("coral", "ff7f50"), ("cornflowerblue", "6495ed"), ("cornsilk", "fff8dc"), ("crimson", "dc143c"),
        ("cyan", "00ffff"), ("darkblue", "00008b"), ("darkcyan", "008b8b"), ("darkgoldenrod", "b8860b"),
        ("darkgray", "a9a9a9"), ("darkgreen", "006400"), ("darkgrey", "a9a9a9"), ("darkkhaki", "bdb76b"),
        ("darkmagenta", "8b008b"), ("darkolivegreen", "556b2f"), ("darkorange", "ff8c00"), ("darkorchid", "9932cc"),
        ("darkred", "8b0000"), ("darksalmon", "e9967a"), ("darkseagreen", "8fbc8f"), ("darkslateblue", "483d8b"),
        ("darkslategray", "2f4f4f"), ("darkslategrey", "2f4f4f"), ("darkturquoise", "00ced1"), ("darkviolet", "9400d3"),
        ("deeppink", "ff1493"), ("deepskyblue", "00bfff"), ("dimgray", "696969"), ("dimgrey", "696969"),
        ("dodgerblue", "1e90ff"), ("firebrick", "b22222"), ("floralwhite", "fffaf0"), ("forestgreen", "228b22"),
        ("fuchsia", "ff00ff"), ("gainsboro", "dcdcdc"), ("ghostwhite", "f8f8ff"), ("gold", "ffd700"),
        ("goldenrod", "daa520"), ("gray", "808080"), ("green", "008000"), ("greenyellow", "adff2f"),
        ("grey", "808080"), ("honeydew", "f0fff0"), ("hotpink", "ff69b4"), ("indianred", "cd5c5c"),
        ("indigo", "4b0082"), ("ivory", "fffff0"), ("khaki", "f0e68c"), ("lavender", "e6e6fa"),
        ("lavenderblush", "fff0f5"), ("lawngreen", "7cfc00"), ("lemonchiffon", "fffacd"), ("lightblue", "add8e6"),
        ("lightcoral", "f08080"), ("lightcyan", "e0ffff"), ("lightgoldenrodyellow", "fafad2"), ("lightgray", "d3d3d3"),
        ("lightgreen", "90ee90"), ("lightgrey", "d3d3d3"), ("lightpink", "ffb6c1"), ("lightsalmon", "ffa07a"),
        ("lightseagreen", "20b2aa"), ("lightskyblue", "87cefa"), ("lightslategray", "778899"), ("lightslategrey", "778899"),
        ("lightsteelblue", "b0c4de"), ("lightyellow", "ffffe0"), ("lime", "00ff00"), ("limegreen", "32cd32"),
        ("linen", "faf0e6"), ("magenta", "ff00ff"), ("maroon", "800000"), ("mediumaquamarine", "66cdaa"),
        ("mediumblue", "0000cd"), ("mediumorchid", "ba55d3"), ("mediumpurple", "9370db"), ("mediumseagreen", "3cb371"),
        ("mediumslateblue", "7b68ee"), ("mediumspringgreen", "00fa9a"), ("mediumturquoise", "48d1cc"), ("mediumvioletred", "c71585"),
        ("midnightblue", "191970"), ("mintcream", "f5fffa"), ("mistyrose", "ffe4e1"), ("moccasin", "ffe4b5"),
        ("navajowhite", "ffdead"), ("navy", "000080"), ("oldlace", "fdf5e6"), ("olive", "808000"),
        ("olivedrab", "6b8e23"), ("orange", "ffa500"), ("orangered", "ff4500"), ("orchid", "da70d6"),
        ("palegoldenrod", "eee8aa"), ("palegreen", "98fb98"), ("paleturquoise", "afeeee"), ("palevioletred", "db7093"),
        ("papayawhip", "ffefd5"), ("peachpuff", "ffdab9"), ("peru", "cd853f"), ("pink", "ffc0cb"),
        ("plum", "dda0dd"), ("powderblue", "b0e0e6"), ("purple", "800080"), ("rebeccapurple", "663399"),
        ("red", "ff0000"), ("rosybrown", "bc8f8f"), ("royalblue", "4169e1"), ("saddlebrown", "8b4513"),
        ("salmon", "fa8072"), ("sandybrown", "f4a460"), ("seagreen", "2e8b57"), ("seashell", "fff5ee"),
        ("sienna", "a0522d"), ("silver", "c0c0c0"), ("skyblue", "87ceeb"), ("slateblue", "6a5acd"),
        ("slategray", "708090"), ("slategrey", "708090"), ("snow", "fffafa"), ("springgreen", "00ff7f"),
        ("steelblue", "4682b4"), ("tan", "d2b48c"), ("teal", "008080"), ("thistle", "d8bfd8"),
        ("tomato", "ff6347"), ("turquoise", "40e0d0"), ("violet", "ee82ee"), ("wheat", "f5deb3"),
        ("white", "ffffff"), ("whitesmoke", "f5f5f5"), ("yellow", "ffff00"), ("yellowgreen", "9acd32"),
    ];
    NAMES.iter().find(|(n, _)| *n == name).map(|(_, h)| *h)
}

// --- Números ----------------------------------------------------------------------------------

/// Número em qualquer base comum → detalhe com as outras bases (inteiros) ou só o valor.
fn number_detail(t: &str) -> Option<String> {
    let (neg, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let clean: String = body.chars().filter(|c| *c != '_').collect();
    let lower = clean.to_ascii_lowercase();
    let based = |prefix: &str, radix: u32| -> Option<i128> {
        let digits = lower.strip_prefix(prefix)?;
        (!digits.is_empty()).then(|| i128::from_str_radix(digits, radix).ok())?
    };
    let (value, base) = if let Some(v) = based("0x", 16) {
        (v, 16)
    } else if let Some(v) = based("0b", 2) {
        (v, 2)
    } else if let Some(v) = based("0o", 8) {
        (v, 8)
    } else if !lower.is_empty() && lower.chars().all(|c| c.is_ascii_digit()) {
        (lower.parse::<i128>().ok()?, 10)
    } else {
        // Decimal com casas ou separador de milhar ("1.234,56", "1,234.56", "3.14", "1e-3").
        let valid = lower.chars().all(|c| c.is_ascii_digit() || ".,e+-".contains(c))
            && lower.chars().next().is_some_and(|c| c.is_ascii_digit())
            && lower.chars().filter(|c| *c == 'e').count() <= 1;
        if !valid {
            return None;
        }
        let normalized = normalize_decimal(&lower)?;
        let v: f64 = normalized.parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        return Some("Número decimal".to_string());
    };
    let v = if neg { -value } else { value };
    if v.unsigned_abs() > u64::MAX as u128 {
        return None;
    }
    let abs = v.unsigned_abs() as u64;
    let sign = if v < 0 { "-" } else { "" };
    let dec = format!("{sign}{}", group(abs));
    let hex = format!("{sign}0x{abs:X}");
    let bin = format!("{sign}0b{abs:b}");
    let oct = format!("{sign}0o{abs:o}");
    let parts: Vec<String> = match base {
        16 => vec![dec, bin, oct],
        2 => vec![dec, hex, oct],
        8 => vec![dec, hex, bin],
        _ => vec![hex, bin, oct],
    };
    // Binário muito longo polui: só até 32 dígitos.
    Some(parts.into_iter().filter(|p| p.len() <= 40).collect::<Vec<_>>().join(" · "))
}

/// "1.234,56" → "1234.56"; "1,234.56" → "1234.56"; "3,14" → "3.14".
fn normalize_decimal(t: &str) -> Option<String> {
    let (mantissa, exp) = match t.find('e') {
        Some(i) => (&t[..i], &t[i..]),
        None => (t, ""),
    };
    let last_dot = mantissa.rfind('.');
    let last_comma = mantissa.rfind(',');
    let decimal_sep = match (last_dot, last_comma) {
        (Some(d), Some(c)) => Some(if d > c { '.' } else { ',' }),
        (Some(_), None) => (mantissa.matches('.').count() == 1).then_some('.'),
        (None, Some(_)) => (mantissa.matches(',').count() == 1).then_some(','),
        (None, None) => None,
    };
    // Parte inteira com separador de milhar: grupos de 3 depois do primeiro (1 a 3 dígitos).
    // Sem isso, "192.168.0.1" e "1.2.3" virariam números.
    let (int_part, frac) = match decimal_sep.and_then(|sep| mantissa.rfind(sep)) {
        Some(i) => (&mantissa[..i], &mantissa[i + 1..]),
        None => (mantissa, ""),
    };
    let groups: Vec<&str> = int_part.split(['.', ',']).collect();
    let ok_groups = groups.iter().all(|g| !g.is_empty() && g.chars().all(|c| c.is_ascii_digit()))
        && (groups.len() == 1 || (groups[0].len() <= 3 && groups[1..].iter().all(|g| g.len() == 3)));
    if !ok_groups || !frac.chars().all(|c| c.is_ascii_digit()) || (decimal_sep.is_some() && frac.is_empty()) {
        return None;
    }
    let mut out: String = groups.concat();
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Some(out + exp)
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    out
}

// --- Outros -----------------------------------------------------------------------------------

fn is_email(t: &str) -> bool {
    let t = t.strip_prefix("mailto:").unwrap_or(t);
    let Some((local, domain)) = t.split_once('@') else { return false };
    !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && domain.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-')
}

fn is_url(t: &str) -> bool {
    let lower = t.to_ascii_lowercase();
    ["http://", "https://", "ftp://", "www."].iter().any(|p| lower.starts_with(p) && lower.len() > p.len() + 2)
}

fn is_path(t: &str) -> bool {
    let b = t.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    let unc = t.starts_with("\\\\") && t.len() > 3;
    let unix = (t.starts_with('/') || t.starts_with("~/")) && t[1..].contains('/') && !t.contains("//");
    drive || unc || unix
}

fn is_phone(t: &str) -> bool {
    // Datas ("2026-12-19", "19-12-2026") e CPF ("123.456.789-09") não são telefones.
    let groups: Vec<usize> = t.split(['-', '.']).map(str::len).collect();
    if t.chars().all(|c| c.is_ascii_digit() || c == '-') && (groups == [4, 2, 2] || groups == [2, 2, 4]) {
        return false;
    }
    if groups == [3, 3, 3, 2] && t.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') {
        return false;
    }
    let digits = t.chars().filter(char::is_ascii_digit).count();
    t.chars().all(|c| c.is_ascii_digit() || " +-().".contains(c))
        && (8..=15).contains(&digits)
        && t.chars().any(|c| "+-() ".contains(c))
        && t.chars().next().is_some_and(|c| c == '+' || c == '(' || c.is_ascii_digit())
}

// --- Variações ("Copiar como…") ----------------------------------------------------------------

/// Outra forma de escrever o mesmo valor (a cor em HSL, o número em hexadecimal…).
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub label: &'static str,
    pub value: String,
    /// Amostra ("#RRGGBBAA") para variações de cor.
    pub color: Option<String>,
}

/// As variações de um texto copiado, sem repetir o próprio texto.
pub fn variants(text: &str, kind: &Kind) -> Vec<Variant> {
    let t = text.trim();
    let list: Vec<(&'static str, String)> = match kind {
        Kind::Color { .. } => parse_color(t).map(color_variants).unwrap_or_default(),
        Kind::Number { .. } => number_variants(t),
        Kind::Path => path_variants(t),
        Kind::Url => url_variants(t),
        Kind::Email => email_variants(t),
        Kind::Phone => {
            let digits: String = t.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
            vec![("Só os dígitos", digits)]
        }
        Kind::Json => json_variants(t),
        Kind::Text => Vec::new(),
    };
    let swatch = match kind {
        Kind::Color { hex, .. } => Some(hex.clone()),
        _ => None,
    };
    let mut out: Vec<Variant> = Vec::new();
    for (label, value) in list {
        if value.is_empty() || value == t || out.iter().any(|v| v.value == value) {
            continue;
        }
        out.push(Variant { label, value, color: swatch.clone() });
    }
    out
}

fn color_variants(c: [u8; 4]) -> Vec<(&'static str, String)> {
    let [r, g, b, a] = c;
    let (h, s, l) = rgb_to_hsl(r, g, b);
    let opaque = a == 255;
    let alpha = format!("{:.2}", a as f32 / 255.0).trim_end_matches('0').trim_end_matches('.').to_string();
    let unit = |v: u8| format!("{:.3}", v as f32 / 255.0).trim_end_matches('0').trim_end_matches('.').to_string();
    let mut v = vec![
        ("HEX", if opaque { format!("#{r:02X}{g:02X}{b:02X}") } else { hex8(c) }),
        ("HEX sem #", if opaque { format!("{r:02X}{g:02X}{b:02X}") } else { hex8(c)[1..].to_string() }),
        ("RGB", if opaque { format!("rgb({r}, {g}, {b})") } else { format!("rgba({r}, {g}, {b}, {alpha})") }),
        ("HSL", if opaque { format!("hsl({h}, {s}%, {l}%)") } else { format!("hsla({h}, {s}%, {l}%, {alpha})") }),
        ("Valores RGB", if opaque { format!("{r}, {g}, {b}") } else { format!("{r}, {g}, {b}, {alpha}") }),
        ("RGB de 0 a 1", if opaque { format!("{}, {}, {}", unit(r), unit(g), unit(b)) } else { format!("{}, {}, {}, {}", unit(r), unit(g), unit(b), unit(a)) }),
    ];
    if opaque {
        if let Some(name) = name_of(&format!("{r:02x}{g:02x}{b:02x}")) {
            v.push(("Nome CSS", name.to_string()));
        }
    }
    v
}

/// Nome do CSS de uma cor ("ff6347" → "tomato"), se houver.
fn name_of(hex6: &str) -> Option<&'static str> {
    // Percorre os nomes conhecidos (o primeiro vence: "aqua" antes de "cyan").
    const PROBE: &[&str] = &[
        "aliceblue", "antiquewhite", "aqua", "aquamarine", "azure", "beige", "bisque", "black", "blanchedalmond",
        "blue", "blueviolet", "brown", "burlywood", "cadetblue", "chartreuse", "chocolate", "coral",
        "cornflowerblue", "cornsilk", "crimson", "darkblue", "darkcyan", "darkgoldenrod", "darkgray", "darkgreen",
        "darkkhaki", "darkmagenta", "darkolivegreen", "darkorange", "darkorchid", "darkred", "darksalmon",
        "darkseagreen", "darkslateblue", "darkslategray", "darkturquoise", "darkviolet", "deeppink",
        "deepskyblue", "dimgray", "dodgerblue", "firebrick", "floralwhite", "forestgreen", "fuchsia", "gainsboro",
        "ghostwhite", "gold", "goldenrod", "gray", "green", "greenyellow", "honeydew", "hotpink", "indianred",
        "indigo", "ivory", "khaki", "lavender", "lavenderblush", "lawngreen", "lemonchiffon", "lightblue",
        "lightcoral", "lightcyan", "lightgoldenrodyellow", "lightgray", "lightgreen", "lightpink", "lightsalmon",
        "lightseagreen", "lightskyblue", "lightslategray", "lightsteelblue", "lightyellow", "lime", "limegreen",
        "linen", "maroon", "mediumaquamarine", "mediumblue", "mediumorchid", "mediumpurple", "mediumseagreen",
        "mediumslateblue", "mediumspringgreen", "mediumturquoise", "mediumvioletred", "midnightblue",
        "mintcream", "mistyrose", "moccasin", "navajowhite", "navy", "oldlace", "olive", "olivedrab", "orange",
        "orangered", "orchid", "palegoldenrod", "palegreen", "paleturquoise", "palevioletred", "papayawhip",
        "peachpuff", "peru", "pink", "plum", "powderblue", "purple", "rebeccapurple", "red", "rosybrown",
        "royalblue", "saddlebrown", "salmon", "sandybrown", "seagreen", "seashell", "sienna", "silver", "skyblue",
        "slateblue", "slategray", "snow", "springgreen", "steelblue", "tan", "teal", "thistle", "tomato",
        "turquoise", "violet", "wheat", "white", "whitesmoke", "yellow", "yellowgreen",
    ];
    PROBE.iter().copied().find(|n| named(n) == Some(hex6))
}

fn number_variants(t: &str) -> Vec<(&'static str, String)> {
    let (neg, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let lower: String = body.chars().filter(|c| *c != '_').collect::<String>().to_ascii_lowercase();
    let based = |prefix: &str, radix: u32| -> Option<i128> {
        let digits = lower.strip_prefix(prefix)?;
        (!digits.is_empty()).then(|| i128::from_str_radix(digits, radix).ok())?
    };
    let int = based("0x", 16)
        .or_else(|| based("0b", 2))
        .or_else(|| based("0o", 8))
        .or_else(|| (!lower.is_empty() && lower.chars().all(|c| c.is_ascii_digit())).then(|| lower.parse().ok())?);
    let sign = if neg { "-" } else { "" };
    if let Some(v) = int {
        if v > u64::MAX as i128 {
            return Vec::new();
        }
        let abs = v as u64;
        let mut out = vec![
            ("Decimal", format!("{sign}{abs}")),
            ("Decimal com separador", format!("{sign}{}", group(abs))),
            ("Hexadecimal", format!("{sign}0x{abs:X}")),
            ("Binário", format!("{sign}0b{abs:b}")),
            ("Octal", format!("{sign}0o{abs:o}")),
        ];
        if abs < 1000 {
            out.remove(1);
        }
        return out;
    }
    // Decimal com casas: o valor em cada convenção.
    let Some(normalized) = normalize_decimal(&lower) else { return Vec::new() };
    let Some((int_part, frac)) = normalized.split_once('.').or(Some((normalized.as_str(), ""))) else {
        return Vec::new();
    };
    if normalized.contains('e') {
        return vec![("Decimal", format!("{sign}{normalized}"))];
    }
    let Ok(int_value) = int_part.parse::<u64>() else { return Vec::new() };
    let grouped = group(int_value);
    let with = |sep: char, dec: char| {
        let g = if sep == '.' { grouped.clone() } else { grouped.replace('.', &sep.to_string()) };
        if frac.is_empty() { format!("{sign}{g}") } else { format!("{sign}{g}{dec}{frac}") }
    };
    vec![
        ("Decimal com ponto", format!("{sign}{normalized}")),
        ("Decimal com vírgula", format!("{sign}{}", normalized.replace('.', ","))),
        ("Formato brasileiro", with('.', ',')),
        ("Formato americano", with(',', '.')),
    ]
}

fn path_variants(t: &str) -> Vec<(&'static str, String)> {
    let b = t.as_bytes();
    let mut out = Vec::new();
    let windows = if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(t.replace('/', "\\"))
    } else if let Some(rest) = t.strip_prefix("/mnt/") {
        // "/mnt/c/Users/x" → "C:\Users\x"
        let mut parts = rest.splitn(2, '/');
        let drive = parts.next().filter(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic());
        drive.map(|d| format!("{}:\\{}", d.to_ascii_uppercase(), parts.next().unwrap_or("").replace('/', "\\")))
    } else {
        None
    };
    if let Some(win) = windows {
        let (drive, rest) = win.split_at(2);
        let tail = rest.trim_start_matches('\\').replace('\\', "/");
        out.push(("Windows", win.clone()));
        out.push(("Com barras /", format!("{drive}/{tail}")));
        out.push(("Caminho do WSL", format!("/mnt/{}/{tail}", drive[..1].to_ascii_lowercase())));
        out.push(("Escapado (\\\\)", win.replace('\\', "\\\\")));
        out.push(("URL de arquivo", format!("file:///{drive}/{}", tail.replace(' ', "%20"))));
    }
    // "\\wsl$\Ubuntu\home\x" ou "\\wsl.localhost\Ubuntu\home\x" → "/home/x"
    let lower = t.to_ascii_lowercase();
    for prefix in ["\\\\wsl$\\", "\\\\wsl.localhost\\"] {
        if lower.starts_with(prefix) {
            let rest = &t[prefix.len()..];
            if let Some((_, inside)) = rest.split_once('\\') {
                out.push(("Caminho no Linux", format!("/{}", inside.replace('\\', "/"))));
            }
        }
    }
    if let Some((_, name)) = t.trim_end_matches(['\\', '/']).rsplit_once(['\\', '/']) {
        out.push(("Só o nome", name.to_string()));
    }
    out
}

fn url_variants(t: &str) -> Vec<(&'static str, String)> {
    let full = if t.to_ascii_lowercase().starts_with("www.") { format!("https://{t}") } else { t.to_string() };
    let after_scheme = full.split_once("://").map(|(_, r)| r).unwrap_or(&full);
    let host = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let domain = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let domain = domain.strip_prefix("www.").unwrap_or(domain).to_string();
    let mut out = vec![("Domínio", domain.clone())];
    // Sem parâmetros de rastreamento (utm_*, fbclid, gclid…).
    if let Some((base, query)) = full.split_once('?') {
        let (query, frag) = match query.split_once('#') {
            Some((q, f)) => (q, format!("#{f}")),
            None => (query, String::new()),
        };
        let kept: Vec<&str> = query
            .split('&')
            .filter(|p| {
                let key = p.split('=').next().unwrap_or("").to_ascii_lowercase();
                !(key.starts_with("utm_") || ["fbclid", "gclid", "mc_cid", "mc_eid", "igshid", "si"].contains(&key.as_str()))
            })
            .collect();
        let clean = if kept.is_empty() { format!("{base}{frag}") } else { format!("{base}?{}{frag}", kept.join("&")) };
        if clean != full {
            out.push(("Sem rastreamento", clean));
        }
        out.push(("Sem parâmetros", base.to_string()));
    }
    out.push(("Link em Markdown", format!("[{domain}]({full})")));
    out
}

fn email_variants(t: &str) -> Vec<(&'static str, String)> {
    let plain = t.strip_prefix("mailto:").unwrap_or(t);
    let mut out = vec![("E-mail", plain.to_string()), ("Link mailto:", format!("mailto:{plain}"))];
    if let Some((user, domain)) = plain.split_once('@') {
        out.push(("Usuário", user.to_string()));
        out.push(("Domínio", domain.to_string()));
    }
    out
}

fn json_variants(t: &str) -> Vec<(&'static str, String)> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(t) else { return Vec::new() };
    let mut out = Vec::new();
    if let Ok(min) = serde_json::to_string(&value) {
        out.push(("JSON compacto", min));
    }
    if let Ok(pretty) = serde_json::to_string_pretty(&value) {
        out.push(("JSON formatado", pretty));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(t: &str) -> &'static str {
        classify(t).tag()
    }

    fn values(t: &str) -> Vec<(&'static str, String)> {
        variants(t, &classify(t)).into_iter().map(|v| (v.label, v.value)).collect()
    }

    #[test]
    fn variacoes() {
        let cor = values("#123");
        assert!(cor.contains(&("HEX", "#112233".into())));
        assert!(cor.contains(&("RGB", "rgb(17, 34, 51)".into())));
        assert!(cor.contains(&("HSL", "hsl(210, 50%, 13%)".into())));
        assert!(cor.contains(&("Valores RGB", "17, 34, 51".into())));
        assert!(values("#FF6347").contains(&("Nome CSS", "tomato".into())));
        // O próprio texto não se repete.
        assert!(!values("rgb(17, 34, 51)").iter().any(|(l, _)| *l == "RGB"));

        let n = values("87999218408");
        assert!(n.contains(&("Decimal com separador", "87.999.218.408".into())));
        assert!(n.contains(&("Hexadecimal", "0x147D2982E8".into())));
        assert!(!n.iter().any(|(l, _)| *l == "Decimal"));
        assert!(values("0xFF").contains(&("Decimal", "255".into())));
        let d = values("1234,5");
        assert!(d.contains(&("Decimal com ponto", "1234.5".into())));
        assert!(d.contains(&("Formato americano", "1,234.5".into())));

        let p = values("C:\\Users\\silva\\Meus Docs");
        assert!(p.contains(&("Caminho do WSL", "/mnt/c/Users/silva/Meus Docs".into())));
        assert!(p.contains(&("URL de arquivo", "file:///C:/Users/silva/Meus%20Docs".into())));
        assert!(values("/mnt/d/proj/a").contains(&("Windows", "D:\\proj\\a".into())));
        assert!(values("\\\\wsl$\\Ubuntu\\home\\x").contains(&("Caminho no Linux", "/home/x".into())));

        let u = values("https://www.github.com/a?utm_source=x&id=2#top");
        assert!(u.contains(&("Domínio", "github.com".into())));
        assert!(u.contains(&("Sem rastreamento", "https://www.github.com/a?id=2#top".into())));
        assert!(values("fulano@exemplo.com").contains(&("Usuário", "fulano".into())));
        assert!(values("texto qualquer").is_empty());
    }

    #[test]
    fn cores() {
        assert_eq!(classify("#FF5733"), Kind::Color { hex: "#FF5733FF".into(), detail: "#FF5733 · rgb(255, 87, 51) · hsl(11, 100%, 60%)".into() });
        assert_eq!(parse_color("#f53"), Some([255, 85, 51, 255]));
        assert_eq!(parse_color("#FF573380"), Some([255, 87, 51, 128]));
        assert_eq!(parse_color("rgb(255, 0, 0)"), Some([255, 0, 0, 255]));
        assert_eq!(parse_color("rgba(0,0,255,0.5)"), Some([0, 0, 255, 128]));
        assert_eq!(parse_color("rgb(255 0 0 / 50%)"), Some([255, 0, 0, 128]));
        assert_eq!(parse_color("hsl(120, 100%, 50%)"), Some([0, 255, 0, 255]));
        assert_eq!(parse_color("RebeccaPurple"), Some([0x66, 0x33, 0x99, 255]));
        assert_eq!(parse_color("#12"), None);
        assert_eq!(parse_color("rgb(300, 0, 0)"), None);
        assert_eq!(tag("tomato"), "Cor");
        assert_eq!(tag("tomato sauce"), "Texto");
    }

    #[test]
    fn numeros() {
        assert_eq!(classify("255"), Kind::Number { detail: "0xFF · 0b11111111 · 0o377".into() });
        assert_eq!(classify("0xFF"), Kind::Number { detail: "255 · 0b11111111 · 0o377".into() });
        assert_eq!(classify("0b1010"), Kind::Number { detail: "10 · 0xA · 0o12".into() });
        assert_eq!(classify("0o17"), Kind::Number { detail: "15 · 0xF · 0b1111".into() });
        assert_eq!(classify("-42"), Kind::Number { detail: "-0x2A · -0b101010 · -0o52".into() });
        assert_eq!(tag("1.234,56"), "Número");
        assert_eq!(tag("3.14"), "Número");
        assert_eq!(tag("1e-3"), "Número");
        assert_eq!(tag("1234567"), "Número");
        assert_eq!(tag("12abc"), "Texto");
        assert_eq!(normalize_decimal("1.234,56").as_deref(), Some("1234.56"));
        assert_eq!(normalize_decimal("1,234.56").as_deref(), Some("1234.56"));
        assert_eq!(normalize_decimal("1.234.567").as_deref(), Some("1234567"));
        // Não são números.
        assert_eq!(tag("192.168.0.1"), "Texto");
        assert_eq!(tag("1.2.3"), "Texto");
        assert_eq!(tag("1,2,3"), "Texto");
        assert_eq!(tag("12.34.567"), "Texto");
    }

    #[test]
    fn outros() {
        assert_eq!(tag("fulano@exemplo.com.br"), "E-mail");
        assert_eq!(tag("https://github.com/x"), "Link");
        assert_eq!(tag("www.google.com"), "Link");
        assert_eq!(tag(r"C:\Users\silva\Documents"), "Caminho");
        assert_eq!(tag("/home/silva/projeto"), "Caminho");
        assert_eq!(tag(r"\\servidor\pasta"), "Caminho");
        assert_eq!(tag("+55 (11) 91234-5678"), "Telefone");
        assert_eq!(tag("1234-5678"), "Telefone");
        assert_eq!(tag("{\"a\": 1}"), "JSON");
        assert_eq!(tag("[1, 2]"), "JSON");
        assert_eq!(tag("{ não é json }"), "Texto");
        assert_eq!(tag("olá mundo"), "Texto");
        assert_eq!(tag("a@b"), "Texto");
        assert_eq!(tag("2026-12-19"), "Texto");
        assert_eq!(tag("19-12-2026"), "Texto");
        assert_eq!(tag("123.456.789-09"), "Texto");
    }
}
