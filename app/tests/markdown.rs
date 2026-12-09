//! Tests sin ventana del Markdown de los mensajes del agente.

use aether_app::markdown::{
    Bloque, DocumentoMarkdown, EstiloInline, MAX_PROFUNDIDAD_ANIDACION, TextoEnriquecido,
    parsear_markdown,
};

const MAX: usize = 256 * 1024;

fn parsear(texto: &str) -> DocumentoMarkdown {
    parsear_markdown(texto, MAX)
}

/// Todo el texto visible del documento, bloque por bloque.
fn visible(bloques: &[Bloque]) -> String {
    let mut salida = String::new();
    for b in bloques {
        match b {
            Bloque::Parrafo(t) | Bloque::Encabezado { contenido: t, .. } => {
                salida.push_str(&t.texto);
            }
            Bloque::Lista { items, .. } => {
                for item in items {
                    salida.push_str(&visible(item));
                }
            }
            Bloque::Cita(hijos) => salida.push_str(&visible(hijos)),
            Bloque::Codigo {
                lenguaje,
                contenido,
            } => {
                if let Some(l) = lenguaje {
                    salida.push_str(l);
                }
                salida.push_str(contenido);
            }
            Bloque::Regla => salida.push_str("---"),
        }
        salida.push('\n');
    }
    salida
}

fn textos(bloques: &[Bloque], salida: &mut Vec<TextoEnriquecido>) {
    for b in bloques {
        match b {
            Bloque::Parrafo(t) | Bloque::Encabezado { contenido: t, .. } => salida.push(t.clone()),
            Bloque::Lista { items, .. } => items.iter().for_each(|i| textos(i, salida)),
            Bloque::Cita(hijos) => textos(hijos, salida),
            Bloque::Codigo { .. } | Bloque::Regla => {}
        }
    }
}

/// Destinos clicables del documento.
fn enlaces(doc: &DocumentoMarkdown) -> Vec<String> {
    let mut todos = Vec::new();
    textos(&doc.bloques, &mut todos);
    todos
        .iter()
        .flat_map(|t| t.enlaces.iter().map(|e| e.url.clone()))
        .collect()
}

fn profundidad(bloques: &[Bloque]) -> usize {
    bloques
        .iter()
        .map(|b| match b {
            Bloque::Cita(hijos) => 1 + profundidad(hijos),
            Bloque::Lista { items, .. } => {
                1 + items.iter().map(|i| profundidad(i)).max().unwrap_or(0)
            }
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// Estilo del tramo que contiene el primer byte de `trozo`.
fn estilo_de(t: &TextoEnriquecido, trozo: &str) -> EstiloInline {
    let inicio = t.texto.find(trozo).expect("trozo presente");
    t.tramos
        .iter()
        .find(|tr| tr.rango.contains(&inicio))
        .map(|tr| tr.estilo.clone())
        .expect("tramo para el trozo")
}

fn sin_peligrosos(texto: &str) {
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

fn parrafo(b: &Bloque) -> &TextoEnriquecido {
    match b {
        Bloque::Parrafo(t) => t,
        otro => panic!("se esperaba un parrafo: {otro:?}"),
    }
}

#[test]
fn parsea_encabezados_enfasis_listas_citas_codigo_y_regla() {
    let texto = "# Título\n## Sub\n### Tercero\n\n\
        Texto **negrita** y *cursiva* y ***ambas*** con `inline`.\n\n\
        - uno\n  - anidado\n- dos\n\n\
        3. primero\n4. segundo\n\n\
        > cita\n\n\
        ---\n\n\
        ```rust\nfn main() {}\n```\n";
    let doc = parsear(texto);
    let b = &doc.bloques;
    assert_eq!(b.len(), 9, "{b:#?}");

    for (i, (nivel, esperado)) in [(1, "Título"), (2, "Sub"), (3, "Tercero")]
        .into_iter()
        .enumerate()
    {
        match &b[i] {
            Bloque::Encabezado {
                nivel: n,
                contenido,
            } => {
                assert_eq!(*n, nivel);
                assert_eq!(contenido.texto, esperado);
            }
            otro => panic!("{otro:?}"),
        }
    }

    let p = parrafo(&b[3]);
    assert_eq!(p.texto, "Texto negrita y cursiva y ambas con inline.");
    let normal = estilo_de(p, "Texto");
    assert!(!normal.negrita && !normal.cursiva && !normal.codigo);
    let negrita = estilo_de(p, "negrita");
    assert!(negrita.negrita && !negrita.cursiva);
    let cursiva = estilo_de(p, "cursiva");
    assert!(cursiva.cursiva && !cursiva.negrita);
    let ambas = estilo_de(p, "ambas");
    assert!(ambas.cursiva && ambas.negrita);
    let codigo = estilo_de(p, "inline");
    assert!(codigo.codigo && !codigo.negrita);
    // Los tramos cubren el texto entero sin huecos.
    let mut fin = 0;
    for tramo in &p.tramos {
        assert_eq!(tramo.rango.start, fin);
        fin = tramo.rango.end;
    }
    assert_eq!(fin, p.texto.len());

    match &b[4] {
        Bloque::Lista { ordenada, items } => {
            assert_eq!(*ordenada, None);
            assert_eq!(items.len(), 2);
            assert_eq!(parrafo(&items[0][0]).texto, "uno");
            match &items[0][1] {
                Bloque::Lista { ordenada, items } => {
                    assert_eq!(*ordenada, None);
                    assert_eq!(parrafo(&items[0][0]).texto, "anidado");
                }
                otro => panic!("{otro:?}"),
            }
            assert_eq!(parrafo(&items[1][0]).texto, "dos");
        }
        otro => panic!("{otro:?}"),
    }
    match &b[5] {
        Bloque::Lista { ordenada, items } => {
            assert_eq!(*ordenada, Some(3));
            assert_eq!(parrafo(&items[1][0]).texto, "segundo");
        }
        otro => panic!("{otro:?}"),
    }
    match &b[6] {
        Bloque::Cita(hijos) => assert_eq!(parrafo(&hijos[0]).texto, "cita"),
        otro => panic!("{otro:?}"),
    }
    assert_eq!(b[7], Bloque::Regla);
    assert_eq!(
        b[8],
        Bloque::Codigo {
            lenguaje: Some("rust".into()),
            contenido: "fn main() {}".into(),
        }
    );
}

#[test]
fn html_crudo_e_imagenes_se_muestran_como_texto_plano_sin_ocultar() {
    let texto = "<script>alert(1)</script>\n\n\
        Texto <b>crudo</b> fin\n\n\
        <!-- comentario -->\n\n\
        ![logo](https://ejemplo.test/a.png)\n";
    let doc = parsear(texto);
    let todo = visible(&doc.bloques);
    for literal in [
        "<script>alert(1)</script>",
        "Texto <b>crudo</b> fin",
        "<!-- comentario -->",
        "![logo](https://ejemplo.test/a.png)",
    ] {
        assert!(todo.contains(literal), "falta {literal:?} en {todo:?}");
    }
    assert!(enlaces(&doc).is_empty(), "{:?}", enlaces(&doc));
    sin_peligrosos(&todo);

    // Las definiciones de referencia tambien quedan a la vista.
    let doc = parsear(
        "Ver [docs].

[docs]: https://docs.rs \"titulo\"
[sobra]: javascript:x
",
    );
    let todo = visible(&doc.bloques);
    assert!(
        todo.contains("[docs]: https://docs.rs \"titulo\""),
        "{todo:?}"
    );
    assert!(todo.contains("[sobra]: javascript:x"), "{todo:?}");
    assert_eq!(enlaces(&doc), vec!["https://docs.rs".to_owned()]);
}

#[test]
fn saneo_neutraliza_controles_y_bidi_incluso_en_entidades_html() {
    let texto = "a\x1b[31mrojo\x1b[0m b\u{202E}c\u{200B}d &#x202E;e &#27;f &ZeroWidthSpace;g\n\n\
        ```py&#x202E;\nx\u{202E}y\n```\n\n\
        [l](https://a.test/&#x202E;x)\n";
    let doc = parsear(texto);
    let todo = visible(&doc.bloques);
    sin_peligrosos(&todo);
    for trozo in [
        "rojo",
        "b\u{FFFD}c\u{FFFD}d",
        "\u{FFFD}e",
        "\u{241B}f",
        "\u{FFFD}g",
    ] {
        assert!(todo.contains(trozo), "falta {trozo:?} en {todo:?}");
    }
    let codigo = doc
        .bloques
        .iter()
        .find_map(|b| match b {
            Bloque::Codigo {
                lenguaje,
                contenido,
            } => Some((lenguaje.clone(), contenido.clone())),
            _ => None,
        })
        .expect("bloque de codigo");
    assert_eq!(codigo.0.as_deref(), Some("py\u{FFFD}"));
    assert_eq!(codigo.1, "x\u{FFFD}y");
    // La URL con un control bidi no es clicable y se ve marcada.
    assert!(enlaces(&doc).is_empty());
    assert!(todo.contains("https://a.test/\u{FFFD}x"), "{todo:?}");
}

#[test]
fn enlaces_muestran_url_real_y_filtran_esquemas_inseguros() {
    let doc = parsear("[ver docs](https://docs.rs/gpui)");
    assert_eq!(enlaces(&doc), vec!["https://docs.rs/gpui".to_owned()]);
    let p = parrafo(&doc.bloques[0]);
    assert!(p.texto.contains("ver docs"));
    assert!(p.texto.contains("https://docs.rs/gpui"), "{:?}", p.texto);
    assert_eq!(&p.texto[p.enlaces[0].rango.clone()], "ver docs");
    assert_eq!(estilo_de(p, "ver docs").enlace, Some(0));
    assert!(estilo_de(p, "https://docs.rs/gpui").tenue);

    let doc = parsear("[https://bueno.test](https://malo.test)");
    assert_eq!(enlaces(&doc), vec!["https://malo.test".to_owned()]);
    assert!(parrafo(&doc.bloques[0]).texto.contains("https://malo.test"));

    for texto in ["[https://docs.rs](https://docs.rs)", "<https://docs.rs>"] {
        let doc = parsear(texto);
        assert_eq!(enlaces(&doc), vec!["https://docs.rs".to_owned()], "{texto}");
        let p = parrafo(&doc.bloques[0]);
        assert_eq!(p.texto.matches("https://docs.rs").count(), 1, "{texto}");
    }

    for (texto, etiqueta, destino) in [
        ("[clic](javascript:alert(1))", "clic", "javascript:alert(1)"),
        (
            "[archivo](file:///etc/passwd)",
            "archivo",
            "file:///etc/passwd",
        ),
        ("[datos](data:text/html,x)", "datos", "data:text/html,x"),
    ] {
        let doc = parsear(texto);
        assert!(enlaces(&doc).is_empty(), "{texto}");
        let p = parrafo(&doc.bloques[0]);
        assert!(p.texto.contains(etiqueta), "{texto}: {:?}", p.texto);
        assert!(p.texto.contains(destino), "{texto}: {:?}", p.texto);
        assert!(p.tramos.iter().all(|t| t.estilo.enlace.is_none()));
    }
}

#[test]
fn streaming_tolera_bloque_codigo_abierto_y_anidacion_profunda_acotada() {
    let doc = parsear("```py\nprint(1)");
    assert_eq!(
        doc.bloques,
        vec![Bloque::Codigo {
            lenguaje: Some("py".into()),
            contenido: "print(1)".into(),
        }]
    );

    let cita = format!("{}hondo", "> ".repeat(100));
    let doc = parsear(&cita);
    assert!(profundidad(&doc.bloques) <= MAX_PROFUNDIDAD_ANIDACION);
    assert!(profundidad(&doc.bloques) >= 1);
    assert!(visible(&doc.bloques).contains("hondo"));

    let lista: String = (0..100)
        .map(|i| format!("{}- nivel{i}\n", "  ".repeat(i)))
        .collect();
    let doc = parsear(&lista);
    assert!(profundidad(&doc.bloques) <= MAX_PROFUNDIDAD_ANIDACION);
    let todo = visible(&doc.bloques);
    assert!(
        todo.contains("nivel0") && todo.contains("nivel99"),
        "{todo}"
    );

    // Texto acotado: no crece sin limite.
    let largo = "palabra ".repeat(10_000);
    let doc = parsear_markdown(&largo, 1024);
    assert!(visible(&doc.bloques).len() <= 1024 + 8);
}
