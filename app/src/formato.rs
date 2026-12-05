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

/// Marca visible en lugar de ESC.
const MARCA_ESC: char = '\u{241B}';
/// Marca visible en lugar de un salto de linea en texto de una sola linea.
const MARCA_SALTO: char = '\u{2424}';
/// Marca visible en lugar de otros controles y del formato invisible.
const MARCA_CONTROL: char = '\u{FFFD}';
/// Tope de parametros e intermedios de una secuencia CSI que se puede quitar.
const MAX_CUERPO_CSI: usize = 32;

/// Caracteres de formato invisibles, separadores de linea o de control bidireccional.
///
/// No incluye los selectores de variacion: ver [`es_selector_variacion`].
fn es_formato_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Selectores de variacion (U+FE00 a U+FE0F y U+E0100 a U+E01EF).
///
/// Son invisibles, asi que se marcan en texto de una linea (nombres, comandos,
/// errores) y se rechazan en URLs, donde podrian disfrazar el contenido. En los
/// mensajes multilinea se conservan porque forman parte de emoji legitimos
/// como `❤️` o `1️⃣`.
fn es_selector_variacion(c: char) -> bool {
    matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Bytes de la secuencia CSI completa y bien formada al inicio de `resto`.
///
/// Solo acepta `ESC [`, parametros `0x30..=0x3F`, intermedios `0x20..=0x2F` y
/// un byte final `0x40..=0x7E`; cualquier otra forma devuelve `None`.
fn largo_csi(resto: &str) -> Option<usize> {
    let cuerpo = resto.strip_prefix("\x1b[")?.as_bytes();
    let parametros = cuerpo
        .iter()
        .take_while(|b| (0x30..=0x3f).contains(*b))
        .count();
    let intermedios = cuerpo[parametros..]
        .iter()
        .take_while(|b| (0x20..=0x2f).contains(*b))
        .count();
    let largo = parametros + intermedios;
    if largo > MAX_CUERPO_CSI {
        return None;
    }
    match cuerpo.get(largo) {
        Some(0x40..=0x7e) => Some(2 + largo + 1),
        _ => None,
    }
}

/// Hace visibles los controles y el formato invisible sin descartar texto.
///
/// ESC se muestra como `␛` y el resto de controles y caracteres invisibles
/// como `\u{FFFD}`; `\r\n` cuenta como un solo salto de linea. Con `multilinea`
/// conserva `\n` y `\t` y quita solo secuencias CSI completas y bien formadas
/// (colores, estilos); sin `multilinea` no quita nada, muestra los saltos como
/// `␤`, los tabuladores como espacios y marca los selectores de variacion.
///
/// Deja de recorrer en cuanto la salida pasa de `tope` bytes: lo que sigue se
/// descartaria al acotar.
fn limpiar(texto: &str, multilinea: bool, tope: usize) -> String {
    let mut salida = String::with_capacity(texto.len().min(tope.saturating_add(4)));
    let mut i = 0;
    while salida.len() <= tope
        && let Some(c) = texto[i..].chars().next()
    {
        let resto = &texto[i..];
        if multilinea
            && c == '\x1b'
            && let Some(largo) = largo_csi(resto)
        {
            i += largo;
            continue;
        }
        i += c.len_utf8();
        let visible = match c {
            '\r' if resto[1..].starts_with('\n') => continue,
            '\n' if multilinea => '\n',
            '\n' => MARCA_SALTO,
            '\t' if multilinea => '\t',
            '\t' => ' ',
            '\x1b' => MARCA_ESC,
            c if c.is_control() || es_formato_invisible(c) => MARCA_CONTROL,
            c if !multilinea && es_selector_variacion(c) => MARCA_CONTROL,
            c => c,
        };
        salida.push(visible);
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
///
/// No elimina ningun caracter: lo que no se puede mostrar queda marcado.
pub fn sanear_linea_agente(texto: &str, max_bytes: usize) -> String {
    acotar(limpiar(texto, false, max_bytes), max_bytes)
}

/// Texto no confiable multilinea (contenido de mensajes).
pub fn sanear_texto_agente(texto: &str, max_bytes: usize) -> String {
    acotar(limpiar(texto, true, max_bytes), max_bytes)
}

/// Indica si `url` es un destino web que se puede abrir con un clic.
///
/// Solo acepta `http://` y `https://` con algo detras del esquema y sin
/// espacios, controles, formato invisible, selectores de variacion ni marcas
/// de saneamiento.
pub fn es_url_segura(url: &str) -> bool {
    let minusculas = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let resto = if minusculas.starts_with("https://") {
        &url[8..]
    } else if minusculas.starts_with("http://") {
        &url[7..]
    } else {
        return false;
    };
    let host = resto.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
        && !url.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || es_formato_invisible(c)
                || es_selector_variacion(c)
                || matches!(c, MARCA_ESC | MARCA_SALTO | MARCA_CONTROL)
        })
}
