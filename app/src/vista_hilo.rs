//! Panel central: conversacion del hilo, aprobaciones en linea y composer.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use aether_app::formato::{Segmento, es_url_segura, partir_bloques_codigo, sanear_texto_agente};
use aether_app::markdown::{Bloque, TextoEnriquecido};
use aether_app::modelo_hilo::{
    AccionEnvio, AprobacionPendiente, DestinoFoco, ElementoHilo, ModeloHilo, SeguimientoId,
};
use aether_app::puente_motor::{NotificacionHilo, OrdenHilo, PuenteMotor};
use aether_core::dominio::Rol;
use aether_core::ids::AprobacionId;
use aether_proveedores::agente::DecisionAgente;
use gpui::{
    AnyElement, App, ClipboardItem, Context, ElementId, Entity, FocusHandle, Focusable, Font,
    FontStyle, FontWeight, InteractiveText, IntoElement, ListAlignment, ListState, Render, Rgba,
    SharedString, StyledText, Subscription, Task, TextRun, UnderlineStyle, Window, actions, div,
    list, prelude::*, px, rems,
};

use crate::composer::{EventoComposer, VistaComposer};
use crate::vista::{FUENTE_MONO, Paleta};

actions!(hilo, [Escapar, Permitir, Denegar, Pulsar]);

/// Tope de bytes que se dibujan de un solo mensaje.
const MAX_BYTES_MENSAJE: usize = 256 * 1024;
/// Tiempo que el boton de copiar muestra la confirmacion.
const DURACION_COPIADO: Duration = Duration::from_millis(1_500);
/// Ancho aproximado de un digito (o del punto) en la marca de una lista ordenada.
const ANCHO_DIGITO_MARCA: f32 = 8.;
/// Ancho minimo de la marca de una lista ordenada; cubre "9.".
const MIN_ANCHO_MARCA_ORDENADA: f32 = 16.;

/// Cantidad de digitos decimales de `n`.
fn digitos(n: u64) -> usize {
    n.checked_ilog10().map_or(1, |d| d as usize + 1)
}

/// Bloque de codigo: elemento de la lista y orden del bloque en el mensaje.
type ClaveCodigo = (usize, usize);

pub struct VistaHilo {
    modelo: ModeloHilo,
    lista: ListState,
    composer: Entity<VistaComposer>,
    puente: Rc<PuenteMotor>,
    paleta: Paleta,
    foco_permitir: FocusHandle,
    foco_denegar: FocusHandle,
    focos_codigo: HashMap<ClaveCodigo, FocusHandle>,
    /// Botones Enviar y Cancelar de cada mensaje en cola.
    focos_cola: HashMap<SeguimientoId, (FocusHandle, FocusHandle)>,
    copiado: Option<ClaveCodigo>,
    _copiado: Option<Task<()>>,
    /// Temporizador pendiente para volver a medir el mensaje en vivo.
    volcado: Option<Task<()>>,
    _composer: Subscription,
}

/// Ayuda flotante con la URL real de un enlace.
struct Pista {
    texto: SharedString,
    paleta: Paleta,
}

impl Render for Pista {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.paleta;
        div()
            .max_w(rems(36.))
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(p.separador)
            .bg(p.barra)
            .text_xs()
            .text_color(p.texto)
            .child(self.texto.clone())
    }
}

impl VistaHilo {
    pub fn nueva(
        modelo: ModeloHilo,
        puente: Rc<PuenteMotor>,
        paleta: Paleta,
        cx: &mut Context<Self>,
    ) -> Self {
        let lista = ListState::new(modelo.elementos_len(), ListAlignment::Bottom, px(400.));
        let composer = cx.new(|cx| VistaComposer::nuevo(paleta, cx));
        let suscripcion = cx.subscribe(&composer, |this, _, evento, cx| match evento {
            EventoComposer::Enviar => this.enviar(cx),
            EventoComposer::Interrumpir => this.interrumpir(cx),
        });
        Self {
            modelo,
            lista,
            composer,
            puente,
            paleta,
            foco_permitir: cx.focus_handle().tab_stop(true),
            foco_denegar: cx.focus_handle().tab_stop(true),
            focos_codigo: HashMap::new(),
            focos_cola: HashMap::new(),
            copiado: None,
            _copiado: None,
            volcado: None,
            _composer: suscripcion,
        }
    }

    pub fn foco_composer(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }

    pub fn fijar_paleta(&mut self, paleta: Paleta, cx: &mut Context<Self>) {
        self.paleta = paleta;
        self.composer.update(cx, |c, _| c.fijar_paleta(paleta));
    }

    /// Aplica un aviso del motor y refleja los cambios en la lista.
    ///
    /// Si el turno termino bien y hay mensajes en cola, envia el siguiente
    /// aunque este hilo no sea el que se esta viendo.
    pub fn aplicar(&mut self, notificacion: &NotificacionHilo, cx: &mut Context<Self>) {
        self.modelo.aplicar_notificacion(notificacion);
        match self.modelo.despachar_siguiente_seguimiento() {
            Some(contenido) => self.mandar(contenido, cx),
            None => self.sincronizar(cx),
        }
    }

    fn sincronizar(&mut self, cx: &mut Context<Self>) {
        for e in self.modelo.tomar_cambios() {
            if e.quitados > e.agregados {
                // Los indices posteriores se desplazan: los focos guardados ya no valen.
                self.focos_codigo.retain(|(i, _), _| *i < e.inicio);
                if self.copiado.is_some_and(|(i, _)| i >= e.inicio) {
                    self.copiado = None;
                }
            }
            self.lista.splice(e.rango_viejo(), e.agregados);
        }
        let activo = self.modelo.tiene_turno_activo();
        self.composer
            .update(cx, |c, cx| c.fijar_turno_activo(activo, cx));
        self.programar_volcado(cx);
        cx.notify();
    }

    /// Programa una sola vez el redibujado del mensaje en vivo cuando vence el
    /// intervalo de reinterpretacion, para que el ultimo trozo no quede sin pintar.
    fn programar_volcado(&mut self, cx: &mut Context<Self>) {
        if self.volcado.is_some() {
            return;
        }
        let Some(espera) = self.modelo.proximo_reparseo_vivo(Instant::now()) else {
            return;
        };
        self.volcado = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(espera).await;
            let _ = this.update(cx, |v, cx| {
                v.volcado = None;
                if let Some(i) = v.modelo.indice_en_vivo() {
                    v.lista.splice(i..i + 1, 1);
                }
                cx.notify();
            });
        }));
    }

    /// Envia al agente un mensaje ya registrado en el modelo.
    fn mandar(&mut self, contenido: String, cx: &mut Context<Self>) {
        self.puente.enviar(OrdenHilo::EnviarMensaje {
            hilo: self.modelo.hilo(),
            contenido,
        });
        self.sincronizar(cx);
        let n = self.modelo.elementos_len();
        if n > 0 {
            self.lista.scroll_to_reveal_item(n - 1);
        }
    }

    fn enviar(&mut self, cx: &mut Context<Self>) {
        let modelo = &mut self.modelo;
        let accion = self.composer.update(cx, |c, cx| {
            let accion = modelo.preparar_envio(c.estado_mut());
            cx.notify();
            accion
        });
        match accion {
            Some(AccionEnvio::EnviarAhora(contenido)) => self.mandar(contenido, cx),
            // Encolado, cola llena o texto vacio: solo cambia lo que se ve.
            Some(AccionEnvio::Encolado(_)) | None => cx.notify(),
        }
    }

    fn cancelar_en_cola(&mut self, id: SeguimientoId, cx: &mut Context<Self>) {
        if self.modelo.cancelar_seguimiento(id) {
            cx.notify();
        }
    }

    fn enviar_en_pausa(&mut self, id: SeguimientoId, cx: &mut Context<Self>) {
        if let Some(contenido) = self.modelo.enviar_seguimiento_en_pausa(id) {
            self.mandar(contenido, cx);
        }
    }

    fn copiar_codigo(&mut self, clave: ClaveCodigo, texto: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(texto.to_owned()));
        self.copiado = Some(clave);
        self._copiado = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DURACION_COPIADO).await;
            let _ = this.update(cx, |v, cx| {
                if v.copiado == Some(clave) {
                    v.copiado = None;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn interrumpir(&mut self, cx: &mut Context<Self>) {
        if self.modelo.tiene_turno_activo() {
            self.puente.enviar(OrdenHilo::InterrumpirTurno {
                hilo: self.modelo.hilo(),
            });
            cx.notify();
        }
    }

    fn decidir(&mut self, aprobacion: AprobacionId, permitir: bool, cx: &mut Context<Self>) {
        if !self.modelo.marcar_aprobacion_enviando(aprobacion) {
            return;
        }
        let decision = if permitir {
            DecisionAgente::Permitir
        } else {
            DecisionAgente::Denegar { mensaje: None }
        };
        self.puente.enviar(OrdenHilo::ResolverAprobacion {
            hilo: self.modelo.hilo(),
            aprobacion,
            decision,
        });
        self.sincronizar(cx);
    }

    fn decidir_pendiente(&mut self, permitir: bool, cx: &mut Context<Self>) {
        if let Some(a) = self.modelo.aprobacion_pendiente().map(|a| a.aprobacion) {
            self.decidir(a, permitir, cx);
        }
    }

    fn escapar(&mut self, _: &Escapar, _: &mut Window, cx: &mut Context<Self>) {
        if self.modelo.tiene_turno_activo() {
            self.interrumpir(cx);
        } else {
            // Sin turno, Esc devuelve el foco a la barra (lo atiende la vista padre).
            cx.propagate();
        }
    }

    fn permitir(&mut self, _: &Permitir, _: &mut Window, cx: &mut Context<Self>) {
        self.decidir_pendiente(true, cx);
    }

    fn denegar(&mut self, _: &Denegar, _: &mut Window, cx: &mut Context<Self>) {
        self.decidir_pendiente(false, cx);
    }

    /// Si el foco quedo en los botones de una tarjeta que ya no se pinta, lo
    /// devuelve al composer. Con otra tarjeta pendiente, los mismos botones se
    /// pintan en ella y el foco se queda alli.
    ///
    /// Igual con los botones de un mensaje en cola que ya no esta: el foco pasa
    /// al siguiente mensaje en cola o, si no queda ninguno, al composer.
    fn reubicar_foco(&mut self, window: &Window, cx: &mut Context<Self>) {
        let en_tarjeta =
            self.foco_permitir.is_focused(window) || self.foco_denegar.is_focused(window);
        let mut destino = None;
        if en_tarjeta && self.modelo.destino_foco_aprobacion() == DestinoFoco::Composer {
            destino = Some(self.composer.focus_handle(cx));
        }

        // Si "Enviar" tenia el foco y se deshabilita al empezar un turno, pasa a "Cancelar".
        let mut destino_pausa = None;
        if self.modelo.tiene_turno_activo() {
            let en_pausa: Vec<SeguimientoId> = self
                .modelo
                .cola_seguimiento()
                .iter()
                .filter(|m| m.en_pausa)
                .map(|m| m.id)
                .collect();
            for id in en_pausa {
                let (enviar, cancelar) = self.focos_cola_de(id, cx);
                if enviar.is_focused(window) {
                    destino_pausa = Some(cancelar);
                    break;
                }
            }
        }
        if destino_pausa.is_some() {
            destino = destino_pausa;
        }

        let vigentes: HashSet<SeguimientoId> = self
            .modelo
            .cola_seguimiento()
            .iter()
            .map(|m| m.id)
            .collect();
        let mut perdido = false;
        self.focos_cola.retain(|id, (enviar, cancelar)| {
            let sigue = vigentes.contains(id);
            if !sigue && (enviar.is_focused(window) || cancelar.is_focused(window)) {
                perdido = true;
            }
            sigue
        });
        if perdido {
            destino = Some(match self.modelo.cola_seguimiento().first() {
                Some(m) => self.focos_cola_de(m.id, cx).1,
                None => self.composer.focus_handle(cx),
            });
        }
        if let Some(foco) = destino {
            cx.defer_in(window, move |_, window, _| window.focus(&foco));
        }
    }

    fn focos_cola_de(
        &mut self,
        id: SeguimientoId,
        cx: &mut Context<Self>,
    ) -> (FocusHandle, FocusHandle) {
        self.focos_cola
            .entry(id)
            .or_insert_with(|| {
                (
                    cx.focus_handle().tab_stop(true),
                    cx.focus_handle().tab_stop(true),
                )
            })
            .clone()
    }

    /// Boton pequeño operable con raton y con Enter/Espacio al tener el foco.
    fn boton_accion(
        &self,
        id: impl Into<ElementId>,
        etiqueta: &'static str,
        foco: &FocusHandle,
        accion: impl Fn(&mut Self, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = self.paleta;
        let al_pulsar = accion.clone();
        div()
            .id(id)
            .key_context("Boton")
            .track_focus(foco)
            .on_action(cx.listener(move |this, _: &Pulsar, _, cx| al_pulsar(this, cx)))
            .on_click(cx.listener(move |this, _, _, cx| accion(this, cx)))
            .flex_none()
            .px_2()
            .py_0p5()
            .rounded_md()
            .text_xs()
            .border_1()
            .border_color(p.separador)
            .text_color(p.texto)
            .cursor_pointer()
            .hover(|s| s.bg(p.resaltado))
            .focus(move |s| s.border_color(p.acento).bg(p.resaltado))
            .child(etiqueta)
    }

    /// Boton que no se puede pulsar: sin accion, sin hover y fuera del orden
    /// de tabulacion.
    fn boton_deshabilitado(
        &self,
        id: impl Into<ElementId>,
        etiqueta: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        let p = self.paleta;
        div()
            .id(id)
            .flex_none()
            .px_2()
            .py_0p5()
            .rounded_md()
            .text_xs()
            .border_1()
            .border_color(p.separador)
            .text_color(p.terciario)
            .child(etiqueta)
    }

    /// Franja con los mensajes de seguimiento que esperan sobre el composer.
    ///
    /// Tiene un alto maximo y se desplaza para no empujar el composer ni la
    /// conversacion cuando la cola esta llena.
    fn franja_cola(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let cola = self.modelo.cola_seguimiento().to_vec();
        if cola.is_empty() {
            return None;
        }
        let p = self.paleta;
        let activo = self.modelo.tiene_turno_activo();
        let mut franja = div()
            .id("cola-seguimiento")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(120.))
            .overflow_y_scroll();
        for m in cola {
            let id = m.id;
            let (foco_enviar, foco_cancelar) = self.focos_cola_de(id, cx);
            let indice = id.0 as usize;
            let etiqueta = match (m.en_pausa, activo) {
                (false, _) => "En cola",
                (true, false) => "En pausa · pulsa Enviar para mandarlo",
                (true, true) => "En pausa · envíalo cuando termine el turno",
            };
            let vista_previa = m.contenido.replace(['\n', '\r'], " ");
            let fila = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(p.separador)
                .bg(p.barra)
                .text_xs()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if m.en_pausa { p.aviso } else { p.secundario })
                        .child(etiqueta),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.texto)
                        .child(vista_previa),
                )
                .when(m.en_pausa && !activo, |d| {
                    d.child(self.boton_accion(
                        ("cola-enviar", indice),
                        "Enviar",
                        &foco_enviar,
                        move |this, cx| this.enviar_en_pausa(id, cx),
                        cx,
                    ))
                })
                .when(m.en_pausa && activo, |d| {
                    d.child(self.boton_deshabilitado(("cola-enviar", indice), "Enviar"))
                })
                .child(self.boton_accion(
                    ("cola-cancelar", indice),
                    "Cancelar",
                    &foco_cancelar,
                    move |this, cx| this.cancelar_en_cola(id, cx),
                    cx,
                ));
            franja = franja.child(fila);
        }
        Some(franja.into_any_element())
    }

    /// Runs de estilo para dibujar un texto enriquecido con la fuente base.
    fn runs(
        &self,
        t: &TextoEnriquecido,
        fuente: &Font,
        color: Rgba,
        negrita: bool,
    ) -> Vec<TextRun> {
        let p = self.paleta;
        t.tramos
            .iter()
            .map(|tramo| {
                let e = &tramo.estilo;
                let mut font = fuente.clone();
                if e.negrita || negrita {
                    font.weight = FontWeight::BOLD;
                }
                if e.cursiva {
                    font.style = FontStyle::Italic;
                }
                if e.codigo {
                    font.family = FUENTE_MONO.into();
                }
                let color = if e.enlace.is_some() {
                    p.acento
                } else if e.tenue {
                    p.secundario
                } else {
                    color
                };
                TextRun {
                    len: tramo.rango.len(),
                    font,
                    color: color.into(),
                    background_color: e.codigo.then(|| p.codigo_inline.into()),
                    underline: e.enlace.map(|_| UnderlineStyle {
                        thickness: px(1.),
                        color: Some(p.acento.into()),
                        wavy: false,
                    }),
                    strikethrough: None,
                }
            })
            .collect()
    }

    /// Parrafo o encabezado; los enlaces seguros solo se abren con un clic.
    ///
    /// Los enlaces no tienen acceso por teclado: gpui no da foco a
    /// `InteractiveText`, asi que se abren con un clic y la URL real se ve en
    /// la pista al pasar el raton.
    fn texto_md(
        &self,
        t: &TextoEnriquecido,
        id: ElementId,
        fuente: &Font,
        color: Rgba,
        negrita: bool,
    ) -> AnyElement {
        let estilado = StyledText::new(SharedString::from(t.texto.clone()))
            .with_runs(self.runs(t, fuente, color, negrita));
        if t.enlaces.is_empty() {
            return estilado.into_any_element();
        }
        let p = self.paleta;
        let enlaces: Rc<[(Range<usize>, String)]> = t
            .enlaces
            .iter()
            .map(|e| (e.rango.clone(), e.url.clone()))
            .collect();
        let rangos = enlaces.iter().map(|(r, _)| r.clone()).collect();
        let al_clic = enlaces.clone();
        InteractiveText::new(id, estilado)
            .on_click(rangos, move |i, _, cx| {
                if let Some((_, url)) = al_clic.get(i)
                    && es_url_segura(url)
                {
                    cx.open_url(url);
                }
            })
            .tooltip(move |indice, _, cx| {
                let (_, url) = enlaces.iter().find(|(r, _)| r.contains(&indice))?;
                let texto = SharedString::from(url.clone());
                Some(cx.new(|_| Pista { texto, paleta: p }).into())
            })
            .into_any_element()
    }

    fn bloque_codigo(
        &mut self,
        clave: ClaveCodigo,
        lenguaje: Option<&str>,
        contenido: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.paleta;
        let foco = self
            .focos_codigo
            .entry(clave)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let etiqueta = if self.copiado == Some(clave) {
            "Copiado"
        } else {
            "Copiar"
        };
        let texto = contenido.to_owned();
        let boton = self.boton_accion(
            ElementId::Name(format!("copiar-{}-{}", clave.0, clave.1).into()),
            etiqueta,
            &foco,
            move |this, cx| this.copiar_codigo(clave, &texto, cx),
            cx,
        );
        div()
            .w_full()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(p.borde_codigo)
            .bg(p.codigo)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(p.borde_codigo)
                    .text_xs()
                    .child(
                        div().min_w_0().truncate().text_color(p.terciario).child(
                            lenguaje
                                .filter(|l| !l.trim().is_empty())
                                .unwrap_or("código")
                                .to_owned(),
                        ),
                    )
                    .child(boton),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .font_family(FUENTE_MONO)
                    .text_xs()
                    .text_color(p.texto)
                    .child(contenido.to_owned()),
            )
            .into_any_element()
    }

    fn bloques_md(
        &mut self,
        bloques: &[Bloque],
        ix: usize,
        orden: &mut usize,
        fuente: &Font,
        color: Rgba,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut salida = Vec::with_capacity(bloques.len());
        for b in bloques {
            salida.push(self.bloque_md(b, ix, orden, fuente, color, cx));
        }
        salida
    }

    fn bloque_md(
        &mut self,
        bloque: &Bloque,
        ix: usize,
        orden: &mut usize,
        fuente: &Font,
        color: Rgba,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.paleta;
        *orden += 1;
        let n = *orden;
        let id = || ElementId::Name(format!("md-{ix}-{n}").into());
        match bloque {
            Bloque::Parrafo(t) => self.texto_md(t, id(), fuente, color, false),
            Bloque::Encabezado { nivel, contenido } => {
                // Cada nivel baja de tamaño o de peso; h4-h6 usan el color
                // secundario, que mantiene contraste AA sobre el fondo y los
                // distingue de un párrafo en negrita.
                let mut fuente = fuente.clone();
                let (caja, color) = match nivel {
                    1 => (div().text_xl(), color),
                    2 => (div().text_lg(), color),
                    3 => (div().text_base(), color),
                    4 => (div().text_sm(), p.secundario),
                    5 => (div().text_size(rems(0.8125)), p.secundario),
                    _ => {
                        fuente.weight = FontWeight::SEMIBOLD;
                        (div().text_xs(), p.secundario)
                    }
                };
                // Margen superior salvo cuando el encabezado abre el mensaje.
                let caja = match (n == 1, nivel) {
                    (true, _) => caja,
                    (false, 1..=3) => caja.pt_3(),
                    (false, _) => caja.pt_2(),
                };
                let negrita = *nivel <= 5;
                caja.child(self.texto_md(contenido, id(), &fuente, color, negrita))
                    .into_any_element()
            }
            Bloque::Lista { ordenada, items } => {
                let mut lista = div().flex().flex_col().gap_1p5();
                // Todas las marcas de una lista ordenada miden lo mismo: el
                // ancho sale de los digitos del mayor numero.
                let ancho_marca = match ordenada {
                    Some(inicio) => {
                        let mayor = inicio.saturating_add(items.len().saturating_sub(1) as u64);
                        px(ANCHO_DIGITO_MARCA * (digitos(mayor) + 1) as f32)
                            .max(px(MIN_ANCHO_MARCA_ORDENADA))
                    }
                    None => px(14.),
                };
                for (k, item) in items.iter().enumerate() {
                    let marca = match ordenada {
                        Some(inicio) => format!("{}.", inicio.saturating_add(k as u64)),
                        None => "•".to_owned(),
                    };
                    let hijos = self.bloques_md(item, ix, orden, fuente, color, cx);
                    lista = lista.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .min_w(ancho_marca)
                                    .when(ordenada.is_some(), |d| {
                                        d.w(ancho_marca).flex().justify_end()
                                    })
                                    .text_color(p.secundario)
                                    .child(marca),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .children(hijos),
                            ),
                    );
                }
                lista.into_any_element()
            }
            Bloque::Cita(hijos) => {
                let hijos = self.bloques_md(hijos, ix, orden, fuente, p.secundario, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pl_3()
                    .border_l_2()
                    .border_color(p.borde_cita)
                    .children(hijos)
                    .into_any_element()
            }
            Bloque::Codigo {
                lenguaje,
                contenido,
            } => self.bloque_codigo((ix, n), lenguaje.as_deref(), contenido, cx),
            Bloque::Regla => div()
                .w_full()
                .h(px(1.))
                .my_2()
                .bg(p.separador)
                .into_any_element(),
        }
    }

    fn segmentos(p: &Paleta, contenido: &str) -> Vec<AnyElement> {
        let limpio = sanear_texto_agente(contenido, MAX_BYTES_MENSAJE);
        partir_bloques_codigo(&limpio)
            .into_iter()
            .map(|s| match s {
                Segmento::Texto(t) => div().child(t).into_any_element(),
                Segmento::Codigo {
                    lenguaje,
                    contenido,
                } => div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(p.borde_codigo)
                    .bg(p.codigo)
                    .when_some(lenguaje, |d, l| {
                        d.child(div().text_xs().text_color(p.terciario).child(l))
                    })
                    .child(
                        div()
                            .font_family(FUENTE_MONO)
                            .text_xs()
                            .text_color(p.texto)
                            .child(contenido),
                    )
                    .into_any_element(),
            })
            .collect()
    }

    fn boton(
        &self,
        foco: Option<&FocusHandle>,
        habilitado: bool,
        aprobacion: AprobacionId,
        permitir: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.paleta;
        let (id, etiqueta) = if permitir {
            ("permitir", "Permitir")
        } else {
            ("denegar", "Denegar")
        };
        div()
            .id(id)
            .key_context("Boton")
            .when_some(foco, |d, f| d.track_focus(f))
            .on_action(cx.listener(move |this, _: &Pulsar, _, cx| {
                this.decidir(aprobacion, permitir, cx);
            }))
            .px_3()
            .py_0p5()
            .rounded_md()
            .text_xs()
            .border_1()
            .border_color(if permitir {
                p.borde_aprobacion
            } else {
                p.separador
            })
            .text_color(if habilitado { p.texto } else { p.terciario })
            .focus(move |s| s.border_color(p.acento).bg(p.resaltado))
            .when(habilitado, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(p.resaltado))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.decidir(aprobacion, permitir, cx);
                    }))
            })
            .child(etiqueta)
    }

    fn tarjeta(
        &self,
        a: &AprobacionPendiente,
        primera: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.paleta;
        let habilitado = !a.enviando;
        let (foco_si, foco_no) = if primera {
            (Some(&self.foco_permitir), Some(&self.foco_denegar))
        } else {
            (None, None)
        };
        div()
            .w_full()
            .px_6()
            .py_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.borde_aprobacion)
                    .bg(p.barra)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .child(div().text_color(p.aviso).child("Permiso solicitado"))
                            .child(div().text_color(p.texto).child(a.herramienta.clone())),
                    )
                    .when(!a.descripcion.is_empty(), |d| {
                        d.child(
                            div()
                                .font_family(FUENTE_MONO)
                                .text_xs()
                                .text_color(p.texto)
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(p.codigo)
                                .child(a.descripcion.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(self.boton(foco_si, habilitado, a.aprobacion, true, cx))
                            .child(self.boton(foco_no, habilitado, a.aprobacion, false, cx))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.terciario)
                                    .child(if a.enviando {
                                        "Enviando…"
                                    } else {
                                        "Ctrl/⌘+Enter permite · Ctrl/⌘+Retroceso deniega"
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn elemento(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = self.paleta;
        let (rol, en_vivo) = match self.modelo.elemento(ix) {
            None => return div().into_any_element(),
            Some(ElementoHilo::Aprobacion(a)) => {
                let a = a.clone();
                let es_primera =
                    self.modelo.aprobacion_pendiente().map(|a| a.aprobacion) == Some(a.aprobacion);
                return self.tarjeta(&a, es_primera, cx);
            }
            Some(ElementoHilo::Mensaje { rol, en_vivo, .. }) => (*rol, *en_vivo),
        };
        let hijos = if rol == Rol::Asistente {
            let documento = self.modelo.documento_markdown(ix, Instant::now());
            if en_vivo {
                self.programar_volcado(cx);
            }
            let fuente = window.text_style().font();
            let mut orden = 0;
            match documento {
                Some(d) => self.bloques_md(&d.bloques, ix, &mut orden, &fuente, p.texto, cx),
                None => Vec::new(),
            }
        } else {
            match self.modelo.elemento(ix) {
                Some(ElementoHilo::Mensaje { contenido, .. }) => Self::segmentos(&p, contenido),
                _ => Vec::new(),
            }
        };
        let cuerpo = div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .children(hijos)
            .when(en_vivo, |d| {
                d.child(div().text_xs().text_color(p.terciario).child("…"))
            });
        match rol {
            // La burbuja se alinea a la derecha como elemento de una columna:
            // asi su ancho se limita en el eje cruzado antes de medir el alto.
            // En una fila, el alto se calculaba con el ancho sin limitar y el
            // texto partido en varias lineas se salia de la burbuja.
            Rol::Usuario => div()
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .px_6()
                .pt_4()
                .pb_3()
                .child(
                    cuerpo
                        .max_w(rems(40.))
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(p.superficie_usuario)
                        .text_color(p.texto),
                )
                .into_any_element(),
            Rol::Asistente => div()
                .w_full()
                .px_6()
                .py_3()
                .child(cuerpo.text_color(p.texto))
                .into_any_element(),
            Rol::Sistema | Rol::Herramienta => div()
                .w_full()
                .px_6()
                .py_1p5()
                .child(cuerpo.text_xs().text_color(p.secundario))
                .into_any_element(),
        }
    }
}

impl Render for VistaHilo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reubicar_foco(window, cx);
        let p = self.paleta;
        let estado = self.modelo.linea_estado();
        let activo = self.modelo.tiene_turno_activo();
        let vacio = self.modelo.elementos_len() == 0;
        let cola = self.franja_cola(cx);
        div()
            .key_context("Hilo")
            .on_action(cx.listener(Self::escapar))
            .on_action(cx.listener(Self::permitir))
            .on_action(cx.listener(Self::denegar))
            .size_full()
            .flex()
            .flex_col()
            .bg(p.fondo)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_6()
                    .py_3()
                    .border_b_1()
                    .border_color(p.separador)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_base()
                            .text_color(p.texto)
                            .child(self.modelo.titulo().to_owned()),
                    )
                    .when_some(estado, |d, (texto, alerta)| {
                        d.child(
                            div()
                                .flex_none()
                                .max_w(rems(28.))
                                .truncate()
                                .text_xs()
                                .text_color(if alerta { p.error } else { p.secundario })
                                .child(texto),
                        )
                    }),
            )
            .child(if vacio {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(p.terciario)
                    .child("Escribe el primer mensaje para empezar.")
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(self.lista.clone(), cx.processor(Self::elemento))
                            .size_full()
                            .py_3(),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .flex_none()
                    .px_6()
                    .pb_4()
                    .pt_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(cola)
                    .child(self.composer.clone())
                    .child(div().text_xs().text_color(p.terciario).child(if activo {
                        "Enter encola un mensaje de seguimiento · Shift+Enter nueva línea · Esc interrumpe el turno"
                    } else {
                        "Enter envía · Shift+Enter nueva línea · Esc vuelve a la barra"
                    })),
            )
    }
}
