//! Tests de saneamiento de texto del agente y particion de bloques de codigo.

use aether_app::formato::{
    Segmento, partir_bloques_codigo, sanear_linea_agente, sanear_texto_agente,
};

fn sin_caracteres_peligrosos(texto: &str) {
    for c in texto.chars() {
        assert!(
            !c.is_control() || c == '\n' || c == '\t',
            "control {c:?} en {texto:?}"
        );
        assert!(
            !matches!(
                c,
                '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}' | '\u{061C}'
            ),
            "formato invisible {c:?} en {texto:?}"
        );
    }
}

#[test]
fn sanear_elimina_ansi_controles_y_bidi() {
    let crudo =
        "\x1b[31mrojo\x1b[0m y \x1b]0;titulo\x07fin\0\r\x07 a\u{202E}b\u{200B}c\u{2066}d\u{2069}";
    let limpio = sanear_texto_agente(crudo, 1024);
    sin_caracteres_peligrosos(&limpio);
    assert_eq!(limpio, "rojo y fin abcd");

    // OSC terminado con ESC \ y secuencias de dos caracteres.
    let osc = sanear_texto_agente("a\x1b]8;;http://x\x1b\\enlace\x1b]8;;\x1b\\b\x1bMc", 1024);
    assert_eq!(osc, "aenlacebc");

    // El texto multilinea conserva saltos y tabuladores; la linea los aplana.
    let multilinea = sanear_texto_agente("uno\n\tdos\r\ntres", 1024);
    assert_eq!(multilinea, "uno\n\tdos\ntres");
    let linea = sanear_linea_agente("uno\n\tdos\r\ntres\x1b[1m!", 1024);
    sin_caracteres_peligrosos(&linea);
    assert!(!linea.contains('\n') && !linea.contains('\t'));
    assert_eq!(linea, "uno  dos tres!");
}

#[test]
fn sanear_acota_respetando_limites_utf8() {
    let texto = "áéíóú😀😀😀ñ".repeat(20);
    for max in 0..64 {
        let corto = sanear_texto_agente(&texto, max);
        assert!(corto.len() <= max, "{max}: {} bytes", corto.len());
        assert!(texto.starts_with(corto.trim_end_matches('…')));
        let linea = sanear_linea_agente(&texto, max);
        assert!(linea.len() <= max);
    }
    let acotado = sanear_texto_agente(&texto, 40);
    assert!(acotado.ends_with('…'));
    // Un texto que cabe no se modifica.
    assert_eq!(sanear_texto_agente("😀 hola", 64), "😀 hola");
}

#[test]
fn partir_bloques_codigo_separa_texto_y_codigo_con_lenguaje() {
    let texto = "# Titulo\nHola **mundo**\n- uno\n\n```rust\nfn main() {\n    println!(\"hola\");\n}\n```\nDespués del bloque.";
    let segmentos = partir_bloques_codigo(texto);
    assert_eq!(
        segmentos,
        vec![
            Segmento::Texto("# Titulo\nHola **mundo**\n- uno".into()),
            Segmento::Codigo {
                lenguaje: Some("rust".into()),
                contenido: "fn main() {\n    println!(\"hola\");\n}".into(),
            },
            Segmento::Texto("Después del bloque.".into()),
        ]
    );

    // Sin cercas todo es texto plano.
    assert_eq!(
        partir_bloques_codigo("solo `inline` y **negrita**"),
        vec![Segmento::Texto("solo `inline` y **negrita**".into())]
    );
    // Bloque sin lenguaje.
    assert_eq!(
        partir_bloques_codigo("```\nx = 1\n```"),
        vec![Segmento::Codigo {
            lenguaje: None,
            contenido: "x = 1".into(),
        }]
    );
    assert!(partir_bloques_codigo("").is_empty());
}

#[test]
fn partir_bloques_codigo_tolera_bloque_abierto_en_streaming() {
    let segmentos = partir_bloques_codigo("Ejecuta:\n```sh\nls -la\ncd /");
    assert_eq!(
        segmentos,
        vec![
            Segmento::Texto("Ejecuta:".into()),
            Segmento::Codigo {
                lenguaje: Some("sh".into()),
                contenido: "ls -la\ncd /".into(),
            },
        ]
    );
    // Recien abierto, aun sin contenido.
    assert_eq!(
        partir_bloques_codigo("Mira\n```py"),
        vec![
            Segmento::Texto("Mira".into()),
            Segmento::Codigo {
                lenguaje: Some("py".into()),
                contenido: String::new(),
            },
        ]
    );
}
