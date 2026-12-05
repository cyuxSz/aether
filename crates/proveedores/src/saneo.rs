//! Saneo de texto multilínea no confiable (p. ej. el stderr de un subproceso) antes de mostrarlo.

const ESC: char = '\u{1B}';
const BEL: char = '\u{07}';

/// Quita las secuencias de escape de terminal (CSI, OSC, DCS/SOS/PM/APC y escapes de dos
/// caracteres), convierte `\r\n` en `\n` y sustituye por U+FFFD cualquier otro carácter para
/// el que `prohibido` devuelva `true`, salvo `\n` y `\t`, que se conservan.
pub(crate) fn texto_visible_multilinea(valor: &str, prohibido: impl Fn(char) -> bool) -> String {
    let mut salida = String::with_capacity(valor.len());
    let mut chars = valor.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ESC => saltar_secuencia(&mut chars),
            '\n' | '\t' => salida.push(c),
            '\r' if chars.peek() == Some(&'\n') => {}
            _ if prohibido(c) => salida.push('\u{FFFD}'),
            _ => salida.push(c),
        }
    }
    salida
}

/// Consume el resto de una secuencia de escape cuyo `ESC` ya se leyó.
fn saltar_secuencia(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        // CSI: parámetros e intermedios hasta un byte final en 0x40..=0x7E.
        Some('[') => {
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7E}').contains(&c) {
                    break;
                }
            }
        }
        // Cadenas de control (OSC, DCS, SOS, PM, APC): hasta BEL o ST (`ESC \`).
        Some(']' | 'P' | 'X' | '^' | '_') => {
            while let Some(c) = chars.next() {
                if c == BEL {
                    break;
                }
                if c == ESC {
                    if chars.peek() == Some(&'\\') {
                        chars.next();
                    }
                    break;
                }
            }
        }
        // Escape con intermedios (0x20..=0x2F) y un carácter final.
        Some(c) if ('\u{20}'..='\u{2F}').contains(&c) => {
            while let Some(&c) = chars.peek() {
                chars.next();
                if !('\u{20}'..='\u{2F}').contains(&c) {
                    break;
                }
            }
        }
        // Escape de dos caracteres (o `ESC` al final del texto).
        _ => {}
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn control(c: char) -> bool {
        c.is_control()
    }

    #[test]
    fn quita_secuencias_de_terminal() {
        let sucio =
            "a\u{1B}[31mrojo\u{1B}[0m b\u{1B}]0;titulo\u{07}c\u{1B}]8;;x\u{1B}\\d\u{1B}(Be\u{1B}cf";
        assert_eq!(texto_visible_multilinea(sucio, control), "arojo bcdef");
    }

    #[test]
    fn conserva_saltos_y_tabuladores_y_reemplaza_otros_controles() {
        let sucio = "uno\r\ndos\tx\ry\u{07}z\u{9B}w\n";
        assert_eq!(
            texto_visible_multilinea(sucio, control),
            "uno\ndos\tx\u{FFFD}y\u{FFFD}z\u{FFFD}w\n"
        );
    }

    #[test]
    fn escape_incompleto_al_final_no_falla() {
        assert_eq!(texto_visible_multilinea("a\u{1B}", control), "a");
        assert_eq!(texto_visible_multilinea("a\u{1B}[12", control), "a");
        assert_eq!(texto_visible_multilinea("a\u{1B}]titulo", control), "a");
    }
}
