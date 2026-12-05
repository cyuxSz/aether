//! Texto del agente para mostrar: saneamiento y bloques de codigo cercados.

/// Trozo de un mensaje: texto plano o bloque de codigo cercado con ```.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segmento {
    Texto(String),
    Codigo {
        lenguaje: Option<String>,
        contenido: String,
    },
}

/// Marca de truncado al acotar textos largos.
const PUNTOS: char = '…';

/// Separa el texto en segmentos de texto plano y bloques de codigo.
///
/// Un bloque sin cerrar (habitual durante el streaming) se trata como codigo
/// hasta el final del texto. Los segmentos de texto vacios se omiten.
pub fn partir_bloques_codigo(texto: &str) -> Vec<Segmento> {
    let mut segmentos = Vec::new();
    let mut texto_actual = String::new();
    // Bloque abierto: (longitud de la cerca, lenguaje, contenido).
    let mut bloque: Option<(usize, Option<String>, String)> = None;

    for linea in texto.split_inclusive('\n') {
        let sin_salto = linea.trim_end_matches(['\n', '\r']);
        let recortada = sin_salto.trim_start();
        let cerca = recortada.chars().take_while(|c| *c == '`').count();
        match &mut bloque {
            None if cerca >= 3 => {
                empujar_texto(&mut segmentos, &mut texto_actual);
                let lenguaje = recortada[cerca..].trim();
                let lenguaje = (!lenguaje.is_empty()).then(|| lenguaje.to_owned());
                bloque = Some((cerca, lenguaje, String::new()));
            }
            None => texto_actual.push_str(linea),
            Some((largo, _, _)) if cerca >= *largo && recortada[cerca..].trim().is_empty() => {
                if let Some((_, lenguaje, contenido)) = bloque.take() {
                    segmentos.push(codigo(lenguaje, contenido));
                }
            }
            Some((_, _, contenido)) => contenido.push_str(linea),
        }
    }
    match bloque {
        Some((_, lenguaje, contenido)) => segmentos.push(codigo(lenguaje, contenido)),
        None => empujar_texto(&mut segmentos, &mut texto_actual),
    }
    segmentos
}

fn codigo(lenguaje: Option<String>, mut contenido: String) -> Segmento {
    while contenido.ends_with(['\n', '\r']) {
        contenido.pop();
    }
    Segmento::Codigo {
        lenguaje,
        contenido,
    }
}

fn empujar_texto(segmentos: &mut Vec<Segmento>, texto: &mut String) {
    let recortado = texto.trim_matches(['\n', '\r']);
    if !recortado.trim().is_empty() {
        segmentos.push(Segmento::Texto(recortado.to_owned()));
    }
    texto.clear();
}

/// Caracteres de formato invisibles o de control bidireccional.
fn es_formato_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// Quita secuencias de escape ANSI, controles y formato invisible.
///
/// Con `multilinea` conserva `\n` y `\t`; si no, los convierte en espacios.
fn limpiar(texto: &str, multilinea: bool) -> String {
    let mut salida = String::with_capacity(texto.len());
    let mut chars = texto.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: parametros e intermedios hasta el byte final.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, DCS, SOS, PM, APC: hasta BEL o ESC \.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\t' => salida.push(if multilinea { c } else { ' ' }),
            c if c.is_control() || es_formato_invisible(c) => {}
            c => salida.push(c),
        }
    }
    salida
}

/// Acota a `max_bytes` cortando en limite de caracter y marcando el corte.
fn acotar(mut texto: String, max_bytes: usize) -> String {
    if texto.len() <= max_bytes {
        return texto;
    }
    let marca = PUNTOS.len_utf8();
    let limite = if max_bytes >= marca * 2 {
        max_bytes - marca
    } else {
        max_bytes
    };
    let mut corte = limite;
    while !texto.is_char_boundary(corte) {
        corte -= 1;
    }
    texto.truncate(corte);
    if limite < max_bytes {
        texto.push(PUNTOS);
    }
    texto
}

/// Texto no confiable en una sola linea (nombres, rutas, comandos, errores).
pub fn sanear_linea_agente(texto: &str, max_bytes: usize) -> String {
    acotar(limpiar(texto, false), max_bytes)
}

/// Texto no confiable multilinea (contenido de mensajes).
pub fn sanear_texto_agente(texto: &str, max_bytes: usize) -> String {
    acotar(limpiar(texto, true), max_bytes)
}
