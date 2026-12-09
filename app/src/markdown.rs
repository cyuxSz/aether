//! Markdown de los mensajes del agente, interpretado sin depender de la ventana.
//!
//! Todo el texto pasa por [`crate::formato`] antes de interpretarse y otra vez
//! despues, porque el parser decodifica entidades HTML (`&#x202E;`, `&#27;`)
//! que podrian volver a introducir controles o formato invisible. El HTML
//! crudo y las imagenes se conservan como texto literal: nada se interpreta
//! como marcado activo ni se descarta.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::formato::{es_url_segura, sanear_linea_agente, sanear_texto_agente};

/// Niveles maximos de citas y listas anidadas; lo mas profundo se aplana.
pub const MAX_PROFUNDIDAD_ANIDACION: usize = 8;
/// Longitud maxima de una URL mostrada.
const MAX_BYTES_URL: usize = 2_048;
/// Longitud maxima de la etiqueta de lenguaje de un bloque de codigo.
const MAX_BYTES_LENGUAJE: usize = 64;

/// Mensaje interpretado, listo para dibujar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentoMarkdown {
    pub bloques: Vec<Bloque>,
}

/// Bloque de nivel superior o anidado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bloque {
    Parrafo(TextoEnriquecido),
    Encabezado {
        nivel: u8,
        contenido: TextoEnriquecido,
    },
    Lista {
        /// Numero inicial si la lista es ordenada.
        ordenada: Option<u64>,
        items: Vec<Vec<Bloque>>,
    },
    Cita(Vec<Bloque>),
    Codigo {
        lenguaje: Option<String>,
        contenido: String,
    },
    Regla,
}

/// Texto con estilos por tramos y enlaces clicables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextoEnriquecido {
    pub texto: String,
    /// Tramos contiguos que cubren `texto` entero.
    pub tramos: Vec<TramoEstilo>,
    /// Solo enlaces con URL segura; el resto queda como texto plano.
    pub enlaces: Vec<Enlace>,
}

/// Estilo de un tramo de texto.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EstiloInline {
    pub negrita: bool,
    pub cursiva: bool,
    pub codigo: bool,
    /// Indice en `TextoEnriquecido::enlaces`.
    pub enlace: Option<usize>,
    /// Texto secundario, como la URL real junto a la etiqueta.
    pub tenue: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TramoEstilo {
    pub rango: Range<usize>,
    pub estilo: EstiloInline,
}

/// Enlace clicable: rango de su etiqueta y URL real ya saneada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enlace {
    pub rango: Range<usize>,
    pub url: String,
}

impl TextoEnriquecido {
    fn agregar(&mut self, trozo: &str, estilo: EstiloInline) {
        if trozo.is_empty() {
            return;
        }
        let inicio = self.texto.len();
        self.texto.push_str(trozo);
        let fin = self.texto.len();
        match self.tramos.last_mut() {
            Some(ultimo) if ultimo.estilo == estilo && ultimo.rango.end == inicio => {
                ultimo.rango.end = fin;
            }
            _ => self.tramos.push(TramoEstilo {
                rango: inicio..fin,
                estilo,
            }),
        }
    }

    /// Quita los saltos de linea finales y ajusta tramos y enlaces.
    fn recortar_final(&mut self) {
        let largo = self.texto.trim_end_matches(['\n', '\r']).len();
        self.texto.truncate(largo);
        self.tramos.retain(|t| t.rango.start < largo);
        for t in &mut self.tramos {
            t.rango.end = t.rango.end.min(largo);
        }
        for e in &mut self.enlaces {
            e.rango.start = e.rango.start.min(largo);
            e.rango.end = e.rango.end.min(largo);
        }
    }
}

/// Interpreta `texto` (acotado a `max_bytes`) como CommonMark sin HTML activo.
pub fn parsear_markdown(texto: &str, max_bytes: usize) -> DocumentoMarkdown {
    let limpio = sanear_texto_agente(texto, max_bytes);
    let mut c = Constructor::default();
    let mut parser = Parser::new_ext(&limpio, Options::empty());
    for evento in parser.by_ref() {
        c.evento(evento);
    }
    // Las definiciones de referencia no generan eventos: se muestran tal cual
    // al final para que ningun texto del mensaje quede oculto.
    let mut definiciones: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, d)| d.span.clone())
        .collect();
    definiciones.sort_by_key(|r| r.start);
    let mut documento = c.terminar();
    for rango in definiciones {
        let Some(fuente) = limpio.get(rango) else {
            continue;
        };
        let mut texto = TextoEnriquecido::default();
        texto.agregar(
            fuente.trim(),
            EstiloInline {
                tenue: true,
                ..EstiloInline::default()
            },
        );
        if !texto.texto.is_empty() {
            documento.bloques.push(Bloque::Parrafo(texto));
        }
    }
    documento
}

/// Contenedor abierto mientras se recorren los eventos.
enum Marco {
    Cita(Vec<Bloque>),
    Lista {
        ordenada: Option<u64>,
        items: Vec<Vec<Bloque>>,
    },
    Item(Vec<Bloque>),
    /// Contenedor por encima del limite de anidacion: su contenido va al de afuera.
    Aplanado,
}

enum TipoInline {
    Parrafo,
    Encabezado(u8),
}

struct EnlaceAbierto {
    url: String,
    inicio: usize,
    indice: Option<usize>,
}

#[derive(Default)]
struct Constructor {
    raiz: Vec<Bloque>,
    pila: Vec<Marco>,
    profundidad: usize,
    inline: Option<(TipoInline, TextoEnriquecido)>,
    codigo: Option<(Option<String>, String)>,
    negrita: usize,
    cursiva: usize,
    enlace: Option<EnlaceAbierto>,
    imagenes: Vec<String>,
}

impl Constructor {
    fn estilo(&self) -> EstiloInline {
        EstiloInline {
            negrita: self.negrita > 0,
            cursiva: self.cursiva > 0,
            codigo: false,
            enlace: self.enlace.as_ref().and_then(|e| e.indice),
            tenue: false,
        }
    }

    fn inline(&mut self) -> &mut TextoEnriquecido {
        &mut self
            .inline
            .get_or_insert_with(|| (TipoInline::Parrafo, TextoEnriquecido::default()))
            .1
    }

    fn texto(&mut self, trozo: &str, estilo: EstiloInline) {
        self.inline().agregar(trozo, estilo);
    }

    /// Bloques del contenedor real mas interno.
    fn destino(&mut self) -> &mut Vec<Bloque> {
        let real = self
            .pila
            .iter()
            .rposition(|m| !matches!(m, Marco::Aplanado));
        match real.map(|i| &mut self.pila[i]) {
            Some(Marco::Cita(v) | Marco::Item(v)) => v,
            Some(Marco::Lista { items, .. }) => {
                if items.is_empty() {
                    items.push(Vec::new());
                }
                items.last_mut().expect("al menos un item")
            }
            Some(Marco::Aplanado) | None => &mut self.raiz,
        }
    }

    fn empujar(&mut self, bloque: Bloque) {
        self.destino().push(bloque);
    }

    fn cerrar_inline(&mut self) {
        let Some((tipo, mut texto)) = self.inline.take() else {
            return;
        };
        texto.recortar_final();
        if texto.texto.is_empty() {
            return;
        }
        self.empujar(match tipo {
            TipoInline::Parrafo => Bloque::Parrafo(texto),
            TipoInline::Encabezado(nivel) => Bloque::Encabezado {
                nivel,
                contenido: texto,
            },
        });
    }

    fn abrir_contenedor(&mut self, marco: Marco) {
        self.cerrar_inline();
        if self.profundidad < MAX_PROFUNDIDAD_ANIDACION {
            self.profundidad += 1;
            self.pila.push(marco);
        } else {
            self.pila.push(Marco::Aplanado);
        }
    }

    fn cerrar_marco(&mut self) {
        self.cerrar_inline();
        match self.pila.pop() {
            Some(Marco::Cita(hijos)) => {
                self.profundidad -= 1;
                if !hijos.is_empty() {
                    self.empujar(Bloque::Cita(hijos));
                }
            }
            Some(Marco::Lista { ordenada, items }) => {
                self.profundidad -= 1;
                if !items.is_empty() {
                    self.empujar(Bloque::Lista { ordenada, items });
                }
            }
            Some(Marco::Item(hijos)) => {
                if let Some(Marco::Lista { items, .. }) = self.pila.last_mut() {
                    items.push(hijos);
                }
            }
            Some(Marco::Aplanado) | None => {}
        }
    }

    fn abrir_enlace(&mut self, destino: &str) {
        let url = sanear_linea_agente(destino, MAX_BYTES_URL);
        let segura = es_url_segura(destino);
        let texto = self.inline();
        let inicio = texto.texto.len();
        let indice = segura.then(|| {
            texto.enlaces.push(Enlace {
                rango: inicio..inicio,
                url: url.clone(),
            });
            texto.enlaces.len() - 1
        });
        self.enlace = Some(EnlaceAbierto {
            url,
            inicio,
            indice,
        });
    }

    fn cerrar_enlace(&mut self) {
        let Some(abierto) = self.enlace.take() else {
            return;
        };
        let texto = self.inline();
        let fin = texto.texto.len();
        let etiqueta = texto.texto[abierto.inicio..].trim().to_owned();
        if let Some(i) = abierto.indice {
            texto.enlaces[i].rango = abierto.inicio..fin;
        }
        if etiqueta.is_empty() {
            // Sin etiqueta, la propia URL es lo que se ve (y se pulsa).
            let inicio = texto.texto.len();
            texto.agregar(
                &abierto.url,
                EstiloInline {
                    enlace: abierto.indice,
                    ..EstiloInline::default()
                },
            );
            if let Some(i) = abierto.indice {
                texto.enlaces[i].rango = inicio..texto.texto.len();
            }
        } else if etiqueta != abierto.url {
            let tenue = EstiloInline {
                tenue: true,
                ..EstiloInline::default()
            };
            texto.agregar(&format!(" ({})", abierto.url), tenue);
        }
    }

    fn evento(&mut self, evento: Event<'_>) {
        if self.codigo.is_some() {
            match evento {
                Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => {
                    if let Some((_, contenido)) = &mut self.codigo {
                        contenido.push_str(&sanear_texto_agente(&t, usize::MAX));
                    }
                }
                Event::End(TagEnd::CodeBlock) => self.cerrar_codigo(),
                _ => {}
            }
            return;
        }
        match evento {
            Event::Start(tag) => self.inicio(tag),
            Event::End(tag) => self.fin(tag),
            Event::Text(t) => {
                let estilo = self.estilo();
                self.texto(&sanear_linea_agente(&t, usize::MAX), estilo);
            }
            Event::Code(t) => {
                let estilo = EstiloInline {
                    codigo: true,
                    ..self.estilo()
                };
                self.texto(&sanear_linea_agente(&t, usize::MAX), estilo);
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                let estilo = self.estilo();
                self.texto(&sanear_texto_agente(&t, usize::MAX), estilo);
            }
            Event::InlineMath(t) | Event::DisplayMath(t) | Event::FootnoteReference(t) => {
                let estilo = self.estilo();
                self.texto(&sanear_linea_agente(&t, usize::MAX), estilo);
            }
            Event::SoftBreak | Event::HardBreak => {
                let estilo = self.estilo();
                self.texto("\n", estilo);
            }
            Event::Rule => {
                self.cerrar_inline();
                self.empujar(Bloque::Regla);
            }
            Event::TaskListMarker(hecho) => {
                let estilo = self.estilo();
                self.texto(if hecho { "[x] " } else { "[ ] " }, estilo);
            }
        }
    }

    fn inicio(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => {
                self.cerrar_inline();
                self.inline = Some((TipoInline::Parrafo, TextoEnriquecido::default()));
            }
            Tag::Heading { level, .. } => {
                self.cerrar_inline();
                self.inline = Some((
                    TipoInline::Encabezado(level as u8),
                    TextoEnriquecido::default(),
                ));
            }
            Tag::BlockQuote(_) => self.abrir_contenedor(Marco::Cita(Vec::new())),
            Tag::List(ordenada) => self.abrir_contenedor(Marco::Lista {
                ordenada,
                items: Vec::new(),
            }),
            Tag::Item => {
                self.cerrar_inline();
                if matches!(self.pila.last(), Some(Marco::Lista { .. })) {
                    self.pila.push(Marco::Item(Vec::new()));
                } else {
                    self.pila.push(Marco::Aplanado);
                }
            }
            Tag::CodeBlock(tipo) => {
                self.cerrar_inline();
                let lenguaje = match tipo {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .map(|l| sanear_linea_agente(l, MAX_BYTES_LENGUAJE)),
                    CodeBlockKind::Indented => None,
                };
                self.codigo = Some((lenguaje, String::new()));
            }
            Tag::Emphasis => self.cursiva += 1,
            Tag::Strong => self.negrita += 1,
            Tag::Link { dest_url, .. } => self.abrir_enlace(&dest_url),
            Tag::Image { dest_url, .. } => {
                let estilo = self.estilo();
                self.texto("![", estilo);
                self.imagenes
                    .push(sanear_linea_agente(&dest_url, MAX_BYTES_URL));
            }
            _ => {}
        }
    }

    fn fin(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock | TagEnd::Heading(_) => self.cerrar_inline(),
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item => self.cerrar_marco(),
            TagEnd::CodeBlock => self.cerrar_codigo(),
            TagEnd::Emphasis => self.cursiva = self.cursiva.saturating_sub(1),
            TagEnd::Strong => self.negrita = self.negrita.saturating_sub(1),
            TagEnd::Link => self.cerrar_enlace(),
            TagEnd::Image => {
                let url = self.imagenes.pop().unwrap_or_default();
                let estilo = self.estilo();
                self.texto(&format!("]({url})"), estilo);
            }
            _ => {}
        }
    }

    fn cerrar_codigo(&mut self) {
        if let Some((lenguaje, mut contenido)) = self.codigo.take() {
            let largo = contenido.trim_end_matches(['\n', '\r']).len();
            contenido.truncate(largo);
            self.empujar(Bloque::Codigo {
                lenguaje,
                contenido,
            });
        }
    }

    fn terminar(mut self) -> DocumentoMarkdown {
        self.cerrar_codigo();
        self.cerrar_inline();
        while !self.pila.is_empty() {
            self.cerrar_marco();
        }
        DocumentoMarkdown { bloques: self.raiz }
    }
}
