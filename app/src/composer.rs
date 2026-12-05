//! Caja de texto multilinea para redactar mensajes del hilo.

use std::ops::Range;

use aether_app::modelo_hilo::ComposerEstado;
use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, LayoutId, MouseButton, MouseDownEvent, PaintQuad, Pixels, Point, Rgba,
    SharedString, Style, TextAlign, TextRun, UTF16Selection, Window, WrappedLine, actions, div,
    fill, point, prelude::*, px, relative, size,
};

use crate::vista::Paleta;

actions!(
    composer,
    [
        Enviar,
        SaltoLinea,
        Borrar,
        Suprimir,
        Izquierda,
        Derecha,
        ArribaTexto,
        AbajoTexto,
        Inicio,
        Fin,
        SeleccionarTodo,
        Pegar,
        Copiar,
        Cortar,
    ]
);

/// Peticiones del composer a la vista del hilo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventoComposer {
    Enviar,
    Interrumpir,
}

/// Lineas de la ultima pintura, para traducir posiciones del raton.
struct Disposicion {
    origen: Point<Pixels>,
    alto_linea: Pixels,
    /// Cada linea dura con su offset inicial y su desplazamiento vertical.
    lineas: Vec<(usize, Pixels, WrappedLine)>,
}

pub struct VistaComposer {
    estado: ComposerEstado,
    foco: FocusHandle,
    turno_activo: bool,
    paleta: Paleta,
    disposicion: Option<Disposicion>,
}

impl EventEmitter<EventoComposer> for VistaComposer {}

impl VistaComposer {
    pub fn nuevo(paleta: Paleta, cx: &mut Context<Self>) -> Self {
        Self {
            estado: ComposerEstado::default(),
            foco: cx.focus_handle().tab_stop(true),
            turno_activo: false,
            paleta,
            disposicion: None,
        }
    }

    /// Acceso al estado para modificarlo; olvida la disposicion pintada.
    pub fn estado_mut(&mut self) -> &mut ComposerEstado {
        self.disposicion = None;
        &mut self.estado
    }

    pub fn fijar_paleta(&mut self, paleta: Paleta) {
        self.paleta = paleta;
    }

    pub fn fijar_turno_activo(&mut self, activo: bool, cx: &mut Context<Self>) {
        if self.turno_activo != activo {
            self.turno_activo = activo;
            // Cambia el marcador: las lineas pintadas ya no valen.
            self.disposicion = None;
            cx.notify();
        }
    }

    /// Con turno activo tambien se edita: lo enviado queda en la cola.
    fn editar(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ComposerEstado)) {
        f(self.estado_mut());
        cx.notify();
    }

    fn mover(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ComposerEstado)) {
        f(self.estado_mut());
        cx.notify();
    }

    fn enviar(&mut self, _: &Enviar, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(EventoComposer::Enviar);
    }

    fn salto_linea(&mut self, _: &SaltoLinea, _: &mut Window, cx: &mut Context<Self>) {
        self.editar(cx, ComposerEstado::salto_linea);
    }

    fn borrar(&mut self, _: &Borrar, _: &mut Window, cx: &mut Context<Self>) {
        self.editar(cx, ComposerEstado::borrar_atras);
    }

    fn suprimir(&mut self, _: &Suprimir, _: &mut Window, cx: &mut Context<Self>) {
        self.editar(cx, ComposerEstado::borrar_adelante);
    }

    fn izquierda(&mut self, _: &Izquierda, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::mover_izquierda);
    }

    fn derecha(&mut self, _: &Derecha, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::mover_derecha);
    }

    fn arriba(&mut self, _: &ArribaTexto, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::mover_arriba);
    }

    fn abajo(&mut self, _: &AbajoTexto, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::mover_abajo);
    }

    fn inicio(&mut self, _: &Inicio, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::mover_inicio_linea);
    }

    fn fin(&mut self, _: &Fin, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::mover_fin_linea);
    }

    fn seleccionar_todo(&mut self, _: &SeleccionarTodo, _: &mut Window, cx: &mut Context<Self>) {
        self.mover(cx, ComposerEstado::seleccionar_todo);
    }

    fn pegar(&mut self, _: &Pegar, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(texto) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let texto = texto.replace("\r\n", "\n").replace('\r', "\n");
            self.editar(cx, |e| e.insertar(&texto));
        }
    }

    fn texto_seleccionado(&self) -> Option<String> {
        let rango = self.estado.seleccion();
        (!rango.is_empty()).then(|| self.estado.texto()[rango].to_owned())
    }

    fn copiar(&mut self, _: &Copiar, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(texto) = self.texto_seleccionado() {
            cx.write_to_clipboard(ClipboardItem::new_string(texto));
        }
    }

    fn cortar(&mut self, _: &Cortar, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(texto) = self.texto_seleccionado() {
            cx.write_to_clipboard(ClipboardItem::new_string(texto));
            self.editar(cx, |e| e.insertar(""));
        }
    }

    /// Offset del texto bajo `posicion`, o `None` sin una disposicion vigente.
    fn indice_pintado(&self, posicion: Point<Pixels>) -> Option<usize> {
        let d = self.disposicion.as_ref()?;
        let local = posicion - d.origen;
        let mut elegida = None;
        for (inicio, y, linea) in &d.lineas {
            if local.y >= *y || elegida.is_none() {
                elegida = Some((*inicio, *y, linea));
            }
        }
        let (inicio, y, linea) = elegida?;
        let en_linea = point(local.x, (local.y - y).max(px(0.)));
        let i = match linea.closest_index_for_position(en_linea, d.alto_linea) {
            Ok(i) | Err(i) => i,
        };
        Some(self.estado.piso(inicio + i))
    }

    /// Offset del texto bajo `posicion`; sin disposicion, el final del texto.
    fn indice_en(&self, posicion: Point<Pixels>) -> usize {
        self.indice_pintado(posicion)
            .unwrap_or(self.estado.texto().len())
    }

    fn al_pulsar(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.foco);
        let i = self.indice_en(ev.position);
        let estado = self.estado_mut();
        if ev.modifiers.shift {
            estado.seleccionar_hasta(i);
        } else {
            estado.colocar_cursor(i);
        }
        cx.notify();
    }

    fn rango_a_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.estado.a_utf16(r.start)..self.estado.a_utf16(r.end)
    }

    fn rango_desde_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.estado.desde_utf16(r.start)..self.estado.desde_utf16(r.end)
    }
}

impl Focusable for VistaComposer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.foco.clone()
    }
}

impl EntityInputHandler for VistaComposer {
    fn text_for_range(
        &mut self,
        rango: Range<usize>,
        real: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.rango_desde_utf16(&rango);
        real.replace(self.rango_a_utf16(&r));
        Some(self.estado.texto()[r].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.rango_a_utf16(&self.estado.seleccion()),
            reversed: self.estado.seleccion_invertida(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.estado.marcado().map(|r| self.rango_a_utf16(&r))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.estado_mut().desmarcar();
    }

    fn replace_text_in_range(
        &mut self,
        rango: Option<Range<usize>>,
        texto: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rango = rango.map(|r| self.rango_desde_utf16(&r));
        let texto = texto.replace('\r', "");
        self.editar(cx, |e| match rango {
            Some(r) => e.reemplazar(r, &texto),
            None => e.insertar(&texto),
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        rango: Option<Range<usize>>,
        texto: &str,
        seleccion: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rango = rango.map(|r| self.rango_desde_utf16(&r));
        // La seleccion relativa llega en UTF-16 sobre el texto nuevo.
        let seleccion = seleccion.map(|r| {
            let a_bytes = |n: usize| {
                let mut utf16 = 0;
                for (i, c) in texto.char_indices() {
                    if utf16 >= n {
                        return i;
                    }
                    utf16 += c.len_utf16();
                }
                texto.len()
            };
            a_bytes(r.start)..a_bytes(r.end)
        });
        self.editar(cx, |e| e.reemplazar_y_marcar(rango, texto, seleccion));
    }

    fn bounds_for_range(
        &mut self,
        rango: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let d = self.disposicion.as_ref()?;
        let inicio = self.estado.desde_utf16(rango.start);
        let (base, y, linea) = d.lineas.iter().rev().find(|(base, _, _)| *base <= inicio)?;
        let p = linea.position_for_index(inicio - base, d.alto_linea)?;
        let origen = d.origen + point(p.x, *y + p.y);
        Some(Bounds::new(origen, size(px(1.), d.alto_linea)))
    }

    fn character_index_for_point(
        &mut self,
        posicion: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let i = self.indice_pintado(posicion)?;
        Some(self.estado.a_utf16(i))
    }
}

/// Elemento que pinta el texto con ajuste de linea, cursor y seleccion.
struct TextoComposer {
    composer: Entity<VistaComposer>,
}

struct Preparado {
    lineas: Vec<(usize, Pixels, WrappedLine)>,
    cursor: Option<PaintQuad>,
    seleccion: Vec<PaintQuad>,
    alto_linea: Pixels,
}

impl IntoElement for TextoComposer {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Texto a pintar (o el marcador de posicion) y sus estilos.
fn contenido_visible(
    composer: &VistaComposer,
    window: &Window,
) -> (SharedString, Vec<TextRun>, Pixels, Pixels) {
    let estilo = window.text_style();
    let p = &composer.paleta;
    let (texto, color): (SharedString, Rgba) = if composer.estado.esta_vacio() {
        let marcador = if composer.turno_activo {
            "Escribe un mensaje de seguimiento…"
        } else {
            "Escribe un mensaje…"
        };
        (marcador.into(), p.terciario)
    } else {
        (composer.estado.texto().to_owned().into(), p.texto)
    };
    let run = TextRun {
        len: texto.len(),
        font: estilo.font(),
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let tamano = estilo.font_size.to_pixels(window.rem_size());
    let alto = window.line_height();
    (texto, vec![run], tamano, alto)
}

fn formar(
    texto: SharedString,
    runs: &[TextRun],
    tamano: Pixels,
    ancho: Option<Pixels>,
    alto_linea: Pixels,
    window: &Window,
) -> (Vec<(usize, Pixels, WrappedLine)>, Pixels) {
    let lineas = window
        .text_system()
        .shape_text(texto, tamano, runs, ancho, None)
        .unwrap_or_default();
    let mut salida = Vec::with_capacity(lineas.len());
    let mut base = 0;
    let mut y = px(0.);
    for linea in lineas {
        let alto = linea.size(alto_linea).height.max(alto_linea);
        let largo = linea.len();
        salida.push((base, y, linea));
        base += largo + 1;
        y += alto;
    }
    (salida, y.max(alto_linea))
}

impl Element for TextoComposer {
    type RequestLayoutState = ();
    type PrepaintState = Preparado;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let (texto, runs, tamano, alto_linea) = contenido_visible(self.composer.read(cx), window);
        let mut estilo = Style::default();
        estilo.size.width = relative(1.).into();
        let id = window.request_measured_layout(estilo, move |conocido, disponible, window, _| {
            let ancho = conocido.width.or(match disponible.width {
                AvailableSpace::Definite(a) => Some(a),
                _ => None,
            });
            let (_, alto) = formar(texto.clone(), &runs, tamano, ancho, alto_linea, window);
            size(ancho.unwrap_or(px(0.)), alto)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Preparado {
        let composer = self.composer.read(cx);
        let (texto, runs, tamano, alto_linea) = contenido_visible(composer, window);
        let (lineas, _) = formar(
            texto,
            &runs,
            tamano,
            Some(bounds.size.width),
            alto_linea,
            window,
        );
        let p = composer.paleta;
        let vacio = composer.estado.esta_vacio();
        let sin_lineas = lineas.is_empty();
        let posicion = |i: usize| -> Point<Pixels> {
            if vacio {
                return bounds.origin;
            }
            let Some((base, y, linea)) = lineas.iter().rev().find(|(base, _, _)| *base <= i) else {
                return bounds.origin;
            };
            let p = linea
                .position_for_index(i - base, alto_linea)
                .unwrap_or_default();
            bounds.origin + point(p.x, *y + p.y)
        };

        let cursor = Some(fill(
            Bounds::new(
                posicion(composer.estado.cursor()),
                size(px(1.5), alto_linea),
            ),
            p.acento,
        ));

        let rango = composer.estado.seleccion();
        let mut seleccion = Vec::new();
        if !rango.is_empty() && !vacio && !sin_lineas {
            let color = Rgba {
                a: 0.28,
                ..p.acento
            };
            let a = posicion(rango.start);
            let b = posicion(rango.end);
            if a.y == b.y {
                seleccion.push(fill(
                    Bounds::from_corners(a, point(b.x, b.y + alto_linea)),
                    color,
                ));
            } else {
                seleccion.push(fill(
                    Bounds::from_corners(a, point(bounds.right(), a.y + alto_linea)),
                    color,
                ));
                if b.y > a.y + alto_linea {
                    seleccion.push(fill(
                        Bounds::from_corners(
                            point(bounds.left(), a.y + alto_linea),
                            point(bounds.right(), b.y),
                        ),
                        color,
                    ));
                }
                seleccion.push(fill(
                    Bounds::from_corners(point(bounds.left(), b.y), point(b.x, b.y + alto_linea)),
                    color,
                ));
            }
        }
        Preparado {
            lineas,
            cursor,
            seleccion,
            alto_linea,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        preparado: &mut Preparado,
        window: &mut Window,
        cx: &mut App,
    ) {
        let foco = self.composer.read(cx).foco.clone();
        window.handle_input(
            &foco,
            ElementInputHandler::new(bounds, self.composer.clone()),
            cx,
        );
        for quad in preparado.seleccion.drain(..) {
            window.paint_quad(quad);
        }
        for (_, y, linea) in &preparado.lineas {
            let _ = linea.paint(
                bounds.origin + point(px(0.), *y),
                preparado.alto_linea,
                TextAlign::Left,
                Some(bounds),
                window,
                cx,
            );
        }
        if foco.is_focused(window)
            && let Some(cursor) = preparado.cursor.take()
        {
            window.paint_quad(cursor);
        }
        let lineas = std::mem::take(&mut preparado.lineas);
        let alto_linea = preparado.alto_linea;
        self.composer.update(cx, |c, _| {
            c.disposicion = Some(Disposicion {
                origen: bounds.origin,
                alto_linea,
                lineas,
            });
        });
    }
}

impl Render for VistaComposer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.paleta;
        let enfocado = self.foco.is_focused(window);
        let activo = self.turno_activo;
        let hay_texto = !self.estado.texto().trim().is_empty();
        let boton = |id: &'static str, etiqueta: &'static str, habilitado: bool, evento| {
            div()
                .id(id)
                .flex_none()
                .px_2()
                .py_0p5()
                .rounded_md()
                .text_xs()
                .border_1()
                .border_color(p.separador)
                .text_color(if habilitado { p.texto } else { p.terciario })
                .when(habilitado, |d| {
                    d.cursor_pointer().hover(|s| s.bg(p.resaltado))
                })
                .child(etiqueta)
                .on_click(cx.listener(move |_, _, _, cx| {
                    if habilitado {
                        cx.emit(evento);
                    }
                }))
        };
        let acciones = if activo {
            div()
                .flex()
                .flex_row()
                .gap_1()
                .child(boton(
                    "composer-encolar",
                    "Encolar",
                    hay_texto,
                    EventoComposer::Enviar,
                ))
                .child(boton(
                    "composer-interrumpir",
                    "Interrumpir",
                    true,
                    EventoComposer::Interrumpir,
                ))
        } else {
            div().child(boton(
                "composer-enviar",
                "Enviar",
                hay_texto,
                EventoComposer::Enviar,
            ))
        };
        div()
            .key_context("Composer")
            .track_focus(&self.foco)
            .on_action(cx.listener(Self::enviar))
            .on_action(cx.listener(Self::salto_linea))
            .on_action(cx.listener(Self::borrar))
            .on_action(cx.listener(Self::suprimir))
            .on_action(cx.listener(Self::izquierda))
            .on_action(cx.listener(Self::derecha))
            .on_action(cx.listener(Self::arriba))
            .on_action(cx.listener(Self::abajo))
            .on_action(cx.listener(Self::inicio))
            .on_action(cx.listener(Self::fin))
            .on_action(cx.listener(Self::seleccionar_todo))
            .on_action(cx.listener(Self::pegar))
            .on_action(cx.listener(Self::copiar))
            .on_action(cx.listener(Self::cortar))
            .w_full()
            .flex()
            .flex_row()
            .items_end()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(if enfocado { p.acento } else { p.separador })
            .bg(p.campo)
            .text_sm()
            .child(
                div()
                    .id("composer-texto")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .cursor(CursorStyle::IBeam)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::al_pulsar))
                    .child(TextoComposer {
                        composer: cx.entity(),
                    }),
            )
            .child(acciones.flex_none())
    }
}
