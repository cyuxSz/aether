//! Vista gpui: barra lateral con proyectos e hilos y panel principal.

use aether_app::modelo_barra::{Fila, ModeloBarra};
use aether_app::tema::{Apariencia, Tema};
use aether_core::dominio::EstadoHilo;
use gpui::{
    Context, FocusHandle, Focusable, IntoElement, Render, Rgba, ScrollHandle, Window,
    WindowAppearance, actions, div, prelude::*, px, rgb,
};

actions!(aether, [Arriba, Abajo, Activar, AlternarTema]);

/// Lo que muestra la ventana: el modelo de la barra o el error al abrir el almacen.
pub enum Contenido {
    Modelo(ModeloBarra),
    Error(String),
}

/// Colores de una apariencia.
struct Paleta {
    fondo: Rgba,
    barra: Rgba,
    separador: Rgba,
    texto: Rgba,
    secundario: Rgba,
    terciario: Rgba,
    resaltado: Rgba,
    acento: Rgba,
    punto_inactivo: Rgba,
}

impl Paleta {
    fn de(apariencia: Apariencia) -> Self {
        match apariencia {
            Apariencia::Claro => Self {
                fondo: rgb(0xffffff),
                barra: rgb(0xf3f3f5),
                separador: rgb(0xdcdce0),
                texto: rgb(0x1d1d1f),
                secundario: rgb(0x6e6e73),
                terciario: rgb(0x9a9aa0),
                resaltado: rgb(0xe3e3e8),
                acento: rgb(0x0a63d6),
                punto_inactivo: rgb(0xc4c4ca),
            },
            Apariencia::Oscuro => Self {
                fondo: rgb(0x1e1e20),
                barra: rgb(0x28282b),
                separador: rgb(0x3a3a3e),
                texto: rgb(0xf2f2f4),
                secundario: rgb(0xa1a1a8),
                terciario: rgb(0x75757c),
                resaltado: rgb(0x3a3a3f),
                acento: rgb(0x4c9aff),
                punto_inactivo: rgb(0x58585e),
            },
        }
    }
}

pub struct Vista {
    contenido: Contenido,
    tema: Tema,
    foco: FocusHandle,
    desplazamiento: ScrollHandle,
}

impl Vista {
    pub fn nueva(contenido: Contenido, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        Self {
            contenido,
            tema: Tema::default(),
            foco: cx.focus_handle(),
            desplazamiento: ScrollHandle::new(),
        }
    }

    pub fn foco(&self) -> &FocusHandle {
        &self.foco
    }

    fn apariencia_sistema(window: &Window) -> Apariencia {
        match window.appearance() {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Apariencia::Claro,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Apariencia::Oscuro,
        }
    }

    fn modelo_mut(&mut self) -> Option<&mut ModeloBarra> {
        match &mut self.contenido {
            Contenido::Modelo(m) => Some(m),
            Contenido::Error(_) => None,
        }
    }

    fn arriba(&mut self, _: &Arriba, _: &mut Window, cx: &mut Context<Self>) {
        let desplazamiento = self.desplazamiento.clone();
        if let Some(m) = self.modelo_mut() {
            m.mover_arriba();
            if let Some(i) = m.indice_cursor() {
                desplazamiento.scroll_to_item(i);
            }
            cx.notify();
        }
    }

    fn abajo(&mut self, _: &Abajo, _: &mut Window, cx: &mut Context<Self>) {
        let desplazamiento = self.desplazamiento.clone();
        if let Some(m) = self.modelo_mut() {
            m.mover_abajo();
            if let Some(i) = m.indice_cursor() {
                desplazamiento.scroll_to_item(i);
            }
            cx.notify();
        }
    }

    fn activar(&mut self, _: &Activar, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.modelo_mut() {
            m.activar();
            cx.notify();
        }
    }

    fn alternar_tema(&mut self, _: &AlternarTema, window: &mut Window, cx: &mut Context<Self>) {
        self.tema.alternar(Self::apariencia_sistema(window));
        cx.notify();
    }

    fn mensaje_centrado(p: &Paleta, titulo: &str, detalle: &str) -> gpui::Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .p_6()
            .child(div().text_lg().text_color(p.texto).child(titulo.to_owned()))
            .child(
                div()
                    .text_sm()
                    .text_color(p.secundario)
                    .child(detalle.to_owned()),
            )
    }

    fn barra(&self, p: &Paleta, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let base = div()
            .id("barra")
            .key_context("Barra")
            .track_focus(&self.foco)
            .on_action(cx.listener(Self::arriba))
            .on_action(cx.listener(Self::abajo))
            .on_action(cx.listener(Self::activar))
            .w(px(260.0))
            .flex_none()
            .h_full()
            .bg(p.barra)
            .border_r_1()
            .border_color(p.separador)
            .flex()
            .flex_col();
        let modelo = match &self.contenido {
            Contenido::Modelo(m) if !m.esta_vacio() => m,
            Contenido::Modelo(_) => {
                return base.child(Self::mensaje_centrado(
                    p,
                    "Aún no hay proyectos",
                    "Crea uno para empezar.",
                ));
            }
            Contenido::Error(_) => return base,
        };

        let filas = modelo.filas();
        let mut lista = div()
            .id("lista")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.desplazamiento)
            .p_2()
            .gap_0p5();
        for (i, fila) in filas.iter().enumerate() {
            match fila {
                Fila::Proyecto { nombre, .. } => {
                    let mut bloque = div().flex().flex_col().child(
                        div()
                            .px_2()
                            .pt_3()
                            .pb_1()
                            .text_xs()
                            .text_color(p.secundario)
                            .child(nombre.clone()),
                    );
                    let sin_hilos = !matches!(filas.get(i + 1), Some(Fila::Hilo { .. }));
                    if sin_hilos {
                        bloque = bloque.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_sm()
                                .text_color(p.terciario)
                                .child("Sin hilos"),
                        );
                    }
                    lista = lista.child(bloque);
                }
                Fila::Hilo { id, titulo, estado } => {
                    let id = *id;
                    let es_cursor = modelo.cursor() == Some(id);
                    let es_seleccion = modelo.seleccionado() == Some(id);
                    let color_punto = match estado {
                        EstadoHilo::Ocupado => p.acento,
                        EstadoHilo::Inactivo => p.punto_inactivo,
                    };
                    let fila = div()
                        .id(("hilo", i))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if es_cursor { p.acento } else { p.barra })
                        .when(es_cursor || es_seleccion, |d| d.bg(p.resaltado))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(m) = this.modelo_mut() {
                                m.seleccionar(id);
                            }
                            window.focus(&this.foco);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .size(px(8.0))
                                .flex_none()
                                .rounded_full()
                                .bg(color_punto),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(p.texto)
                                .child(titulo.clone()),
                        );
                    lista = lista.child(fila);
                }
            }
        }
        base.child(lista)
    }

    fn panel(&self, p: &Paleta) -> gpui::Div {
        let panel = div().flex_1().h_full().min_w_0().bg(p.fondo);
        match &self.contenido {
            Contenido::Error(texto) => panel.child(Self::mensaje_centrado(
                p,
                "No se pudo abrir el almacén",
                texto,
            )),
            Contenido::Modelo(m) if m.esta_vacio() => panel.child(Self::mensaje_centrado(
                p,
                "Aún no hay proyectos",
                "Cuando existan, aparecerán en la barra lateral.",
            )),
            Contenido::Modelo(m) => match m.titulo_seleccionado() {
                Some(titulo) => panel.child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_8()
                        .child(
                            div()
                                .text_3xl()
                                .text_color(p.texto)
                                .child(titulo.to_owned()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.secundario)
                                .child("La conversación de este hilo aparecerá aquí."),
                        ),
                ),
                None => panel.child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_lg()
                        .text_color(p.secundario)
                        .child("Selecciona un hilo"),
                ),
            },
        }
    }
}

impl Focusable for Vista {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.foco.clone()
    }
}

impl Render for Vista {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let apariencia = self.tema.efectiva(Self::apariencia_sistema(window));
        let p = Paleta::de(apariencia);
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(p.fondo)
            .text_color(p.texto)
            .on_action(cx.listener(Self::alternar_tema))
            .child(self.barra(&p, cx))
            .child(self.panel(&p))
    }
}
