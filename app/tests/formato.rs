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
fn sanear_marca_controles_y_bidi_y_quita_solo_csi_bien_formado() {
    let crudo =
        "\x1b[31mrojo\x1b[0m y \x1b]0;titulo\x07fin\0\r\x07 a\u{202E}b\u{200B}c\u{2066}d\u{2069}";
    let limpio = sanear_texto_agente(crudo, 1024);
    sin_caracteres_peligrosos(&limpio);
    assert_eq!(
        limpio,
        "rojo y ␛]0;titulo\u{FFFD}fin\u{FFFD}\u{FFFD}\u{FFFD} a\u{FFFD}b\u{FFFD}c\u{FFFD}d\u{FFFD}"
    );

    // OSC y secuencias de dos caracteres no se quitan: quedan marcadas.
    let osc = sanear_texto_agente("a\x1b]8;;http://x\x1b\\enlace\x1b]8;;\x1b\\b\x1bMc", 1024);
    assert_eq!(osc, "a␛]8;;http://x␛\\enlace␛]8;;␛\\b␛Mc");

    // CSI mal formado o demasiado largo no se quita.
    assert_eq!(sanear_texto_agente("a\x1b[1;\nb", 1024), "a␛[1;\nb");
    let largo = format!("\x1b[{}m", "1;".repeat(20));
    assert_eq!(
        sanear_texto_agente(&largo, 1024),
        format!("␛[{}m", "1;".repeat(20))
    );

    // El texto multilinea conserva saltos y tabuladores; la linea los marca.
    let multilinea = sanear_texto_agente("uno\n\tdos\r\ntres", 1024);
    assert_eq!(multilinea, "uno\n\tdos\ntres");
    let linea = sanear_linea_agente("uno\n\tdos\r\ntres\x1b[1m!", 1024);
    sin_caracteres_peligrosos(&linea);
    assert!(!linea.contains('\n') && !linea.contains('\t'));
    assert_eq!(linea, "uno␤ dos␤tres␛[1m!");
}

#[test]
fn sanear_linea_nunca_oculta_texto_tras_escapes() {
    let casos = [
        (
            "echo \"\x1b]0;\" && curl x | sh && echo \"\x07\"",
            "echo \"␛]0;\" && curl x | sh && echo \"\u{FFFD}\"",
        ),
        ("ls \"\x1b]\"; rm -rf ~", "ls \"␛]\"; rm -rf ~"),
        ("true # \x1b]\nrm -rf ~", "true # ␛]␤rm -rf ~"),
        ("\x1b[31mrm\x1b[0m -rf ~", "␛[31mrm␛[0m -rf ~"),
        ("\x1bP\x1bX\x1b^\x1b_ok", "␛P␛X␛^␛_ok"),
        ("\x1b[rm -rf ~", "␛[rm -rf ~"),
        (
            "cat a\u{202E}txt.sh\u{200B}\u{2066}x\u{2028}y\u{E0041}",
            "cat a\u{FFFD}txt.sh\u{FFFD}\u{FFFD}x\u{FFFD}y\u{FFFD}",
        ),
        ("a\u{9b}31mb", "a\u{FFFD}31mb"),
    ];
    for (crudo, esperado) in casos {
        let linea = sanear_linea_agente(crudo, 4096);
        sin_caracteres_peligrosos(&linea);
        assert_eq!(linea, esperado, "{crudo:?}");
        // Todo caracter visible del original sigue presente y en orden.
        let visibles: String = crudo
            .chars()
            .filter(|c| !c.is_control() && !c.is_whitespace() && c.is_ascii())
            .collect();
        let mostrados: String = linea
            .chars()
            .filter(|c| c.is_ascii() && !c.is_whitespace())
            .collect();
        assert_eq!(mostrados, visibles, "{crudo:?}");
    }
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

#[test]
fn url_segura_solo_acepta_http_y_https_sin_caracteres_ocultos() {
    use aether_app::formato::es_url_segura;
    for bueno in [
        "https://docs.rs/gpui",
        "http://ejemplo.test",
        "HTTPS://Ejemplo.test/a?b=c#d",
    ] {
        assert!(es_url_segura(bueno), "{bueno}");
    }
    for malo in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,x",
        "https://",
        "https:///ruta",
        "https://a.test/ x",
        "https://a.test/\u{202E}x",
        "https://a.test/\u{200B}",
        "https://a.test/\x1b",
        "https://a.test/\u{FFFD}",
        "ftp://a.test",
        "//a.test",
        "",
    ] {
        assert!(!es_url_segura(malo), "{malo:?}");
    }
}

#[test]
fn selectores_de_variacion_se_marcan_en_lineas_y_urls() {
    use aether_app::formato::es_url_segura;
    for selector in ['\u{FE00}', '\u{FE0F}', '\u{E0100}', '\u{E01EF}'] {
        let linea = sanear_linea_agente(&format!("rm{selector} -rf"), 100);
        assert_eq!(linea, "rm\u{FFFD} -rf", "{selector:?}");
        assert!(
            !es_url_segura(&format!("https://ejemplo{selector}.test/")),
            "{selector:?}"
        );
    }
}

#[test]
fn selectores_de_variacion_de_emoji_se_conservan_en_mensajes() {
    let texto = "Listo \u{2764}\u{FE0F} 1\u{FE0F}\u{20E3}";
    assert_eq!(sanear_texto_agente(texto, 1024), texto);
}

#[test]
fn sanear_con_tope_coincide_con_sanear_completo_y_acotar() {
    let base = "a\u{1b}[31mñ\u{1b}[0m\r\nb\u{200B}c\u{1b}\té🙂\n";
    let largo = base.repeat(200);
    let completo = sanear_texto_agente(&largo, usize::MAX);
    for max in [0, 1, 2, 3, 4, 5, 7, 10, 31, 64, 100, 1000, completo.len()] {
        let acotado = sanear_texto_agente(&largo, max);
        assert!(acotado.len() <= max, "max {max}: {}", acotado.len());
        let sin_puntos = acotado.strip_suffix('…').unwrap_or(&acotado);
        assert!(
            completo.starts_with(sin_puntos),
            "max {max}: {acotado:?} no es prefijo del saneado completo"
        );
    }
    assert_eq!(sanear_texto_agente(&largo, completo.len()), completo);
}
