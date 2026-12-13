//! Lecturas pasivas de cuota extraídas de mensajes de protocolo de los agentes.
//!
//! Todo es puro y determinista: no lee el reloj, archivos ni red. Solo se
//! inspeccionan mensajes de protocolo (`rate_limit_event`, `usage_update`) y
//! errores de turno; nunca texto del asistente ni salidas de herramientas.

use serde_json::Value;

use crate::acp::ActualizacionUso;
use crate::claude::LimiteTasa;

/// Longitud máxima en bytes del nombre de ventana propagado.
pub const MAX_BYTES_VENTANA: usize = 64;

/// Valor mínimo a partir del cual una marca Unix se interpreta como milisegundos.
const UMBRAL_MS: i64 = 100_000_000_000;

/// Profundidad máxima al recorrer `datos` de un error.
const MAX_PROFUNDIDAD: usize = 6;

/// Lectura de cuota normalizada de cualquier proveedor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LecturaCuota {
    /// Porcentaje usado de la ventana (`0..=100`).
    pub usado_pct: Option<u8>,
    /// Ventana saneada a la que se refiere la lectura.
    pub ventana: Option<String>,
    /// Instante absoluto de reinicio en milisegundos UTC.
    pub reinicio_ms: Option<i64>,
    /// Retardo relativo hasta poder reintentar, en milisegundos.
    pub reintentar_en_ms: Option<u64>,
    /// La cuota está agotada.
    pub agotada: bool,
    /// Costo reportado en dólares.
    pub costo_usd: Option<f64>,
}

/// Estados de `rate_limit_event` que indican cuota agotada.
const ESTADOS_AGOTADA: [&str; 5] = [
    "rejected",
    "rate_limited",
    "limit_reached",
    "exhausted",
    "blocked",
];

/// Códigos estructurados que indican cuota agotada (comparados en minúsculas).
const CODIGOS_AGOTADA: [&str; 6] = [
    "429",
    "resource_exhausted",
    "rate_limit_error",
    "rate_limit_exceeded",
    "quota_exceeded",
    "insufficient_quota",
];

/// Frases de error de protocolo que indican cuota agotada (en minúsculas).
const FRASES_AGOTADA: [&str; 16] = [
    "rate limit",
    "rate_limit",
    "quota exceeded",
    "insufficient_quota",
    "out of quota",
    "cuota agotada",
    "resource_exhausted",
    "resource exhausted",
    "too many requests",
    "http 429",
    "status 429",
    "error 429",
    "hit your limit",
    "usage limit",
    "limit reached",
    "credit balance is too low",
];

const CLAVES_REINICIO: [&str; 6] = [
    "resetsAt",
    "resets_at",
    "resetAt",
    "reset_at",
    "resetTime",
    "reset_time",
];

const CLAVES_REINTENTO: [&str; 5] = [
    "retryAfter",
    "retry_after",
    "retryAfterSeconds",
    "retry_after_seconds",
    "retryDelay",
];

const EXPRESIONES_REINTENTO: [&str; 4] = ["retry after", "try again in", "resets in", "retry in"];

impl LecturaCuota {
    /// `true` si la lectura aporta algún dato de cuota.
    pub fn tiene_datos(&self) -> bool {
        self.usado_pct.is_some()
            || self.ventana.is_some()
            || self.reinicio_ms.is_some()
            || self.reintentar_en_ms.is_some()
            || self.agotada
            || self.costo_usd.is_some()
    }

    /// Normaliza un `rate_limit_event` de Claude Code.
    pub fn desde_limite_tasa(l: &LimiteTasa) -> Self {
        let respaldo = ventana_de_respaldo(&l.info);
        let usado_pct = l
            .utilizacion
            .and_then(porcentaje)
            .or_else(|| respaldo.as_ref().and_then(|r| r.usado_pct));
        let ventana = l
            .tipo_limite
            .as_deref()
            .and_then(sanear_ventana)
            .or_else(|| respaldo.as_ref().and_then(|r| r.ventana.clone()));
        let reinicio_ms = l
            .reinicia_en
            .and_then(marca_unix_a_ms)
            .or_else(|| respaldo.as_ref().and_then(|r| r.reinicio_ms));
        let estado_agotado = l
            .estado
            .as_deref()
            .map(str::to_ascii_lowercase)
            .is_some_and(|e| ESTADOS_AGOTADA.contains(&e.as_str()));
        let usando_excedente = l.info.get("isUsingOverage").and_then(Value::as_bool) == Some(true);
        let agotada = estado_agotado
            || (l.estado.is_none() && respaldo.as_ref().is_some_and(|r| r.agotada))
            || (usado_pct == Some(100) && !usando_excedente);
        Self {
            usado_pct,
            ventana,
            reinicio_ms,
            reintentar_en_ms: None,
            agotada,
            costo_usd: None,
        }
    }

    /// Normaliza un `usage_update` de ACP; `None` si no aporta porcentaje ni costo.
    pub fn desde_uso_acp(u: &ActualizacionUso) -> Option<Self> {
        let usado_pct = match (u.usados, u.tamano) {
            (Some(usados), Some(tamano)) if tamano > 0 => porcentaje(usados as f64 / tamano as f64),
            _ => None,
        };
        let costo_usd = u
            .costo
            .as_ref()
            .filter(|c| c.moneda.eq_ignore_ascii_case("USD"))
            .map(|c| c.monto)
            .filter(|m| m.is_finite() && *m >= 0.0);
        if usado_pct.is_none() && costo_usd.is_none() {
            return None;
        }
        Some(Self {
            ventana: usado_pct.map(|_| "contexto".to_owned()),
            usado_pct,
            costo_usd,
            ..Self::default()
        })
    }
}

/// Convierte una fracción `0.0..=1.0` en porcentaje entero acotado.
fn porcentaje(fraccion: f64) -> Option<u8> {
    fraccion
        .is_finite()
        .then(|| (fraccion.clamp(0.0, 1.0) * 100.0).round() as u8)
}

/// Marca Unix positiva en segundos o milisegundos a milisegundos.
fn marca_unix_a_ms(valor: i64) -> Option<i64> {
    if valor <= 0 {
        None
    } else if valor >= UMBRAL_MS {
        Some(valor)
    } else {
        valor.checked_mul(1_000)
    }
}

/// `true` para caracteres de formato invisibles o de control bidireccional.
fn es_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Quita caracteres de control e invisibles y acota a `MAX_BYTES_VENTANA` bytes.
pub fn sanear_ventana(texto: &str) -> Option<String> {
    let limpio: String = texto
        .chars()
        .filter(|c| !c.is_control() && !es_invisible(*c))
        .collect();
    let limpio = limpio.trim();
    let mut corte = limpio.len().min(MAX_BYTES_VENTANA);
    while !limpio.is_char_boundary(corte) {
        corte -= 1;
    }
    let acotado = limpio[..corte].trim_end();
    (!acotado.is_empty()).then(|| acotado.to_owned())
}

/// Ventana elegida dentro de `unifiedWindows` cuando falta la principal.
fn ventana_de_respaldo(info: &Value) -> Option<LecturaCuota> {
    let ventanas = info.get("unifiedWindows")?.as_object()?;
    let mut elegida: Option<(bool, f64, &String, &Value)> = None;
    for (clave, v) in ventanas {
        let rechazada = v
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|e| ESTADOS_AGOTADA.contains(&e.to_ascii_lowercase().as_str()));
        let uso = v
            .get("utilization")
            .and_then(Value::as_f64)
            .filter(|u| u.is_finite())
            .unwrap_or(f64::NEG_INFINITY);
        let mejor = match elegida {
            None => true,
            Some((r, u, _, _)) => (rechazada, uso) > (r, u),
        };
        if mejor && (rechazada || uso.is_finite()) {
            elegida = Some((rechazada, uso, clave, v));
        }
    }
    let (rechazada, uso, clave, v) = elegida?;
    Some(LecturaCuota {
        usado_pct: if uso.is_finite() {
            porcentaje(uso)
        } else {
            None
        },
        ventana: sanear_ventana(clave),
        reinicio_ms: v
            .get("resetsAt")
            .and_then(Value::as_i64)
            .and_then(marca_unix_a_ms),
        agotada: rechazada,
        ..LecturaCuota::default()
    })
}

/// Detecta un error de cuota agotada a partir de un error de turno de protocolo.
///
/// `codigo` es el código numérico del error (p. ej. JSON-RPC), `texto` su
/// mensaje y `datos` el detalle estructurado. Devuelve `None` para errores que
/// no son de cuota.
pub fn detectar_cuota_agotada(
    codigo: Option<i64>,
    texto: &str,
    datos: Option<&Value>,
) -> Option<LecturaCuota> {
    let minusculas = texto.to_lowercase();
    let reconocido = codigo == Some(429)
        || datos.is_some_and(|d| datos_indican_agotada(d, 0))
        || FRASES_AGOTADA.iter().any(|f| minusculas.contains(f));
    if !reconocido {
        return None;
    }
    let reinicio_ms = datos
        .and_then(|d| buscar_clave(d, &CLAVES_REINICIO, 0))
        .and_then(valor_a_instante_ms)
        .or_else(|| buscar_iso_en_texto(texto));
    let reintentar_en_ms = datos
        .and_then(|d| buscar_clave(d, &CLAVES_REINTENTO, 0))
        .and_then(valor_a_retardo_ms)
        .or_else(|| retardo_en_texto(&minusculas));
    Some(LecturaCuota {
        reinicio_ms,
        reintentar_en_ms,
        agotada: true,
        ..LecturaCuota::default()
    })
}

fn codigo_de_agotada(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_i64() == Some(429),
        Value::String(s) => CODIGOS_AGOTADA.contains(&s.trim().to_ascii_lowercase().as_str()),
        _ => false,
    }
}

fn datos_indican_agotada(v: &Value, profundidad: usize) -> bool {
    if profundidad > MAX_PROFUNDIDAD {
        return false;
    }
    match v {
        Value::Object(mapa) => mapa.iter().any(|(k, hijo)| {
            ((k == "status" || k == "code") && codigo_de_agotada(hijo))
                || datos_indican_agotada(hijo, profundidad + 1)
        }),
        Value::Array(lista) => lista
            .iter()
            .take(32)
            .any(|hijo| datos_indican_agotada(hijo, profundidad + 1)),
        _ => false,
    }
}

fn buscar_clave<'a>(v: &'a Value, claves: &[&str], profundidad: usize) -> Option<&'a Value> {
    if profundidad > MAX_PROFUNDIDAD {
        return None;
    }
    match v {
        Value::Object(mapa) => claves
            .iter()
            .find_map(|c| mapa.get(*c).filter(|x| !x.is_null()))
            .or_else(|| {
                mapa.values()
                    .find_map(|hijo| buscar_clave(hijo, claves, profundidad + 1))
            }),
        Value::Array(lista) => lista
            .iter()
            .take(32)
            .find_map(|hijo| buscar_clave(hijo, claves, profundidad + 1)),
        _ => None,
    }
}

fn valor_a_instante_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
            .and_then(marca_unix_a_ms),
        Value::String(s) => {
            let s = s.trim();
            match s.parse::<i64>() {
                Ok(n) => marca_unix_a_ms(n),
                Err(_) => parsear_iso(s)
                    .filter(|(_, largo)| *largo == s.len())
                    .map(|(ms, _)| ms),
            }
        }
        _ => None,
    }
}

fn valor_a_retardo_ms(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| segundos_a_ms(f, 1_000.0)),
        Value::String(s) => {
            let (cantidad, unidad, _) = leer_cantidad(s.trim())?;
            Some(segundos_a_ms(
                cantidad,
                factor_unidad(&unidad.to_lowercase())?,
            ))
        }
        _ => None,
    }
}

fn segundos_a_ms(cantidad: f64, factor_ms: f64) -> u64 {
    let ms = (cantidad * factor_ms).round();
    if ms >= u64::MAX as f64 {
        u64::MAX
    } else {
        ms as u64
    }
}

/// Milisegundos por unidad; sin unidad se asumen segundos.
fn factor_unidad(unidad: &str) -> Option<f64> {
    match unidad {
        "" | "s" | "sec" | "secs" | "second" | "seconds" | "seg" | "segundo" | "segundos" => {
            Some(1_000.0)
        }
        "ms" | "millisecond" | "milliseconds" => Some(1.0),
        "m" | "min" | "mins" | "minute" | "minutes" | "minuto" | "minutos" => Some(60_000.0),
        "h" | "hr" | "hrs" | "hour" | "hours" | "hora" | "horas" => Some(3_600_000.0),
        _ => None,
    }
}

/// Lee `<número>[espacios]<unidad>` al inicio; devuelve cantidad, unidad y bytes consumidos.
fn leer_cantidad(texto: &str) -> Option<(f64, String, usize)> {
    let bytes = texto.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let cantidad: f64 = texto[..i].parse().ok().filter(|f: &f64| f.is_finite())?;
    let mut j = i;
    while j < bytes.len() && bytes[j] == b' ' {
        j += 1;
    }
    let inicio_unidad = j;
    while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
        j += 1;
    }
    Some((cantidad, texto[inicio_unidad..j].to_owned(), j))
}

/// Busca expresiones como `retry after 45s` o `try again in 15m` en texto en minúsculas.
fn retardo_en_texto(minusculas: &str) -> Option<u64> {
    EXPRESIONES_REINTENTO.iter().find_map(|expresion| {
        minusculas.match_indices(expresion).find_map(|(pos, _)| {
            let resto = minusculas[pos + expresion.len()..].trim_start();
            let (cantidad, unidad, _) = leer_cantidad(resto)?;
            Some(segundos_a_ms(cantidad, factor_unidad(&unidad)?))
        })
    })
}

/// Busca el primer instante ISO-8601/RFC-3339 con zona incrustado en el texto.
fn buscar_iso_en_texto(texto: &str) -> Option<i64> {
    let bytes = texto.as_bytes();
    (0..bytes.len()).find_map(|i| {
        let inicio_valido = bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_digit());
        if !inicio_valido {
            return None;
        }
        parsear_iso(&texto[i..]).map(|(ms, _)| ms)
    })
}

fn digitos(bytes: &[u8], desde: usize, n: usize) -> Option<i64> {
    let parte = bytes.get(desde..desde + n)?;
    if !parte.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        parte
            .iter()
            .fold(0, |acc, d| acc * 10 + i64::from(d - b'0')),
    )
}

/// Días desde la época Unix para una fecha del calendario gregoriano proléptico.
fn dias_desde_epoca(anio: i64, mes: i64, dia: i64) -> i64 {
    let anio = if mes <= 2 { anio - 1 } else { anio };
    let era = anio.div_euclid(400);
    let yoe = anio - era * 400;
    let mp = (mes + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dia - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn dias_del_mes(anio: i64, mes: i64) -> i64 {
    match mes {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (anio % 4 == 0 && anio % 100 != 0) || anio % 400 == 0 => 29,
        _ => 28,
    }
}

/// Parsea `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` al inicio del texto.
///
/// Devuelve los milisegundos UTC y los bytes consumidos.
fn parsear_iso(texto: &str) -> Option<(i64, usize)> {
    let b = texto.as_bytes();
    let anio = digitos(b, 0, 4)?;
    if b.get(4) != Some(&b'-') {
        return None;
    }
    let mes = digitos(b, 5, 2)?;
    if b.get(7) != Some(&b'-') {
        return None;
    }
    let dia = digitos(b, 8, 2)?;
    if !matches!(b.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    let hora = digitos(b, 11, 2)?;
    if b.get(13) != Some(&b':') {
        return None;
    }
    let minuto = digitos(b, 14, 2)?;
    if b.get(16) != Some(&b':') {
        return None;
    }
    let segundo = digitos(b, 17, 2)?;
    if !(1..=12).contains(&mes)
        || dia < 1
        || dia > dias_del_mes(anio, mes)
        || hora > 23
        || minuto > 59
        || segundo > 60
    {
        return None;
    }
    let mut i = 19;
    let mut fraccion_ms = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let inicio = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == inicio {
            return None;
        }
        let mut escala = 100;
        for d in &b[inicio..i.min(inicio + 3)] {
            fraccion_ms += i64::from(d - b'0') * escala;
            escala /= 10;
        }
    }
    let desfase_min = match b.get(i) {
        Some(b'Z' | b'z') => {
            i += 1;
            0
        }
        Some(signo @ (b'+' | b'-')) => {
            let signo = if *signo == b'-' { -1 } else { 1 };
            let horas = digitos(b, i + 1, 2)?;
            if b.get(i + 3) != Some(&b':') {
                return None;
            }
            let minutos = digitos(b, i + 4, 2)?;
            if horas > 23 || minutos > 59 {
                return None;
            }
            i += 6;
            signo * (horas * 60 + minutos)
        }
        _ => return None,
    };
    let segundos = dias_desde_epoca(anio, mes, dia) * 86_400 + hora * 3_600 + minuto * 60 + segundo
        - desfase_min * 60;
    Some((segundos * 1_000 + fraccion_ms, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_con_zona() {
        assert_eq!(
            parsear_iso("2026-12-05T18:00:00Z").map(|x| x.0),
            Some(1_796_493_600_000)
        );
        assert_eq!(
            parsear_iso("2026-12-05T20:00:00.5+02:00").map(|x| x.0),
            Some(1_796_493_600_500)
        );
        assert_eq!(parsear_iso("1970-01-01T00:00:00Z").map(|x| x.0), Some(0));
        assert!(parsear_iso("2026-02-30T00:00:00Z").is_none());
        assert!(parsear_iso("2026-12-05T18:00:00").is_none());
    }
}
