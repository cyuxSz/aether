//! Panel central: conversacion del hilo, aprobaciones en linea y composer.

use std::rc::Rc;

use aether_app::formato::{Segmento, partir_bloques_codigo, sanear_texto_agente};
use aether_app::modelo_hilo::{AprobacionPendiente, DestinoFoco, ElementoHilo, ModeloHilo};
use aether_app::puente_motor::{NotificacionHilo, OrdenHilo, PuenteMotor};
use aether_core::dominio::Rol;
use aether_core::ids::AprobacionId;
use aether_proveedores::agente::DecisionAgente;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, IntoElement, ListAlignment,
    ListState, Render, Subscription, Window, actions, div, list, prelude::*, px, rems,
};

use crate::composer::{EventoComposer, VistaComposer};
use crate::vista::{FUENTE_MONO, Paleta};

actions!(hilo, [Escapar, Permitir, Denegar, Pulsar]);

/// Tope de bytes que se dibujan de un solo mensaje.
const MAX_BYTES_MENSAJE: usize = 256 * 1024;

pub struct VistaHilo {
    modelo: ModeloHilo,
    lista: ListState,
    composer: Entity<VistaComposer>,
    puente: Rc<PuenteMotor>,
    paleta: Paleta,
    foco_permitir: FocusHandle,
    foco_denegar: FocusHandle,
    _composer: Subscription,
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
    pub fn aplicar(&mut self, notificacion: &NotificacionHilo, cx: &mut Context<Self>) {
        self.modelo.aplicar_notificacion(notificacion);
        self.sincronizar(cx);
    }

    fn sincronizar(&mut self, cx: &mut Context<Self>) {
        for e in self.modelo.tomar_cambios() {
            self.lista.splice(e.rango_viejo(), e.agregados);
        }
        let activo = self.modelo.tiene_turno_activo();
        self.composer
            .update(cx, |c, cx| c.fijar_turno_activo(activo, cx));
        cx.notify();
    }

    fn enviar(&mut self, cx: &mut Context<Self>) {
        let modelo = &mut self.modelo;
        let texto = self.composer.update(cx, |c, cx| {
            let texto = modelo.preparar_envio(c.estado_mut());
            cx.notify();
            texto
        });
        let Some(contenido) = texto else {
            return;
        };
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
    fn reubicar_foco(&self, window: &Window, cx: &mut Context<Self>) {
        let en_tarjeta =
            self.foco_permitir.is_focused(window) || self.foco_denegar.is_focused(window);
        if en_tarjeta && self.modelo.destino_foco_aprobacion() == DestinoFoco::Composer {
            let foco = self.composer.focus_handle(cx);
            cx.defer_in(window, move |_, window, _| window.focus(&foco));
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
            .py_1p5()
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

    fn elemento(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = self.paleta;
        let primera = self.modelo.aprobacion_pendiente().map(|a| a.aprobacion);
        match self.modelo.elemento(ix).cloned() {
            None => div().into_any_element(),
            Some(ElementoHilo::Aprobacion(a)) => {
                let es_primera = primera == Some(a.aprobacion);
                self.tarjeta(&a, es_primera, cx)
            }
            Some(ElementoHilo::Mensaje {
                rol,
                contenido,
                en_vivo,
            }) => {
                let cuerpo = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_sm()
                    .children(Self::segmentos(&p, &contenido))
                    .when(en_vivo, |d| {
                        d.child(div().text_xs().text_color(p.terciario).child("…"))
                    });
                match rol {
                    Rol::Usuario => div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .px_6()
                        .py_1p5()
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
                        .py_1p5()
                        .child(cuerpo.text_color(p.texto))
                        .into_any_element(),
                    Rol::Sistema | Rol::Herramienta => div()
                        .w_full()
                        .px_6()
                        .py_1()
                        .child(cuerpo.text_xs().text_color(p.secundario))
                        .into_any_element(),
                }
            }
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
                    .child(self.composer.clone())
                    .child(div().text_xs().text_color(p.terciario).child(if activo {
                        "Esc interrumpe el turno"
                    } else {
                        "Enter envía · Shift+Enter nueva línea · Esc vuelve a la barra"
                    })),
            )
    }
}
