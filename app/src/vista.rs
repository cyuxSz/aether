//! Vista gpui: barra lateral con proyectos e hilos y panel principal.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use aether_app::modelo_barra::{Fila, ModeloBarra};
use aether_app::modelo_hilo::ModeloHilo;
use aether_app::puente_motor::{FabricaReal, NotificacionHilo, PuenteMotor};
use aether_app::tema::{Apariencia, Tema};
use aether_core::almacen::Almacen;
use aether_core::dominio::EstadoHilo;
use aether_core::ids::HiloId;
use gpui::{
    Context, Entity, FocusHandle, Focusable, IntoElement, Render, Rgba, ScrollHandle, Subscription,
    Task, Window, WindowAppearance, actions, div, prelude::*, px, rgb,
};

use crate::vista_hilo::{Escapar, VistaHilo};

actions!(
    aether,
    [
        Arriba,
        Abajo,
        Activar,
        AlternarTema,
        EnfocarBarra,
        EnfocarComposer,
        SiguienteFoco,
        AnteriorFoco,
    ]
);

/// Familia monoespaciada para bloques de codigo.
#[cfg(target_os = "windows")]
pub const FUENTE_MONO: &str = "Consolas";
#[cfg(target_os = "macos")]
pub const FUENTE_MONO: &str = "Menlo";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub const FUENTE_MONO: &str = "DejaVu Sans Mono";

/// Lo que muestra la ventana: el modelo de la barra o el error al abrir el almacen.
pub enum Contenido {
    Modelo {
        barra: ModeloBarra,
        almacen: Arc<Mutex<Almacen>>,
    },
    Error(String),
}

/// Colores de una apariencia.
#[derive(Clone, Copy)]
pub struct Paleta {
    pub fondo: Rgba,
    pub barra: Rgba,
    pub separador: Rgba,
    pub texto: Rgba,
    pub secundario: Rgba,
    pub terciario: Rgba,
    pub resaltado: Rgba,
    pub acento: Rgba,
    pub punto_inactivo: Rgba,
    pub superficie_usuario: Rgba,
    pub campo: Rgba,
    pub codigo: Rgba,
    pub borde_codigo: Rgba,
    /// Fondo del codigo en linea dentro de un parrafo.
    pub codigo_inline: Rgba,
    /// Barra lateral de las citas.
    pub borde_cita: Rgba,
    pub borde_aprobacion: Rgba,
    pub aviso: Rgba,
    pub error: Rgba,
}

impl Paleta {
    pub fn de(apariencia: Apariencia) -> Self {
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
                superficie_usuario: rgb(0xeef1f6),
                campo: rgb(0xffffff),
                codigo: rgb(0xf6f6f8),
                borde_codigo: rgb(0xe4e4e8),
                codigo_inline: rgb(0xeeeef2),
                borde_cita: rgb(0xc8c8cf),
                borde_aprobacion: rgb(0xd08a00),
                aviso: rgb(0x9a6200),
                error: rgb(0xc4281c),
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
                superficie_usuario: rgb(0x2c2d33),
                campo: rgb(0x252528),
                codigo: rgb(0x161618),
                borde_codigo: rgb(0x34343a),
                codigo_inline: rgb(0x303036),
                borde_cita: rgb(0x55555c),
                borde_aprobacion: rgb(0xc99532),
                aviso: rgb(0xf0b450),
                error: rgb(0xff6b5e),
            },
        }
    }
}

pub struct Vista {
    contenido: Contenido,
    tema: Tema,
    foco: FocusHandle,
    desplazamiento: ScrollHandle,
    puente: Option<Rc<PuenteMotor>>,
    hilos: HashMap<HiloId, Entity<VistaHilo>>,
    error_hilo: Option<String>,
    _avisos: Option<Task<()>>,
    _cierre: Subscription,
}

impl Vista {
    pub fn nueva(contenido: Contenido, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        let (puente, avisos) = match &contenido {
            Contenido::Modelo { almacen, .. } => {
                // El puente no lanza hilos ni procesos hasta el primer mensaje.
                let (puente, mut receptor) = PuenteMotor::nuevo(almacen.clone(), FabricaReal);
                let tarea = cx.spawn(async move |this, cx| {
                    while let Some(primera) = receptor.recv().await {
                        let mut tanda = vec![primera];
                        while let Ok(n) = receptor.try_recv() {
                            tanda.push(n);
                        }
                        if this
                            .update(cx, |v, cx| v.aplicar_tanda(&tanda, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                (Some(Rc::new(puente)), Some(tarea))
            }
            Contenido::Error(_) => (None, None),
        };
        let cierre = cx.on_app_quit(|this: &mut Self, _| {
            if let Some(puente) = &this.puente {
                puente.apagar();
            }
            async {}
        });
        Self {
            contenido,
            tema: Tema::default(),
            foco: cx.focus_handle().tab_stop(true),
            desplazamiento: ScrollHandle::new(),
            puente,
            hilos: HashMap::new(),
            error_hilo: None,
            _avisos: avisos,
            _cierre: cierre,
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

    fn paleta(&self, window: &Window) -> Paleta {
        Paleta::de(self.tema.efectiva(Self::apariencia_sistema(window)))
    }

    fn modelo_mut(&mut self) -> Option<&mut ModeloBarra> {
        match &mut self.contenido {
            Contenido::Modelo { barra, .. } => Some(barra),
            Contenido::Error(_) => None,
        }
    }

    fn modelo(&self) -> Option<&ModeloBarra> {
        match &self.contenido {
            Contenido::Modelo { barra, .. } => Some(barra),
            Contenido::Error(_) => None,
        }
    }

    /// Reparte una tanda de avisos del motor y refresca la barra una sola vez.
    fn aplicar_tanda(&mut self, tanda: &[NotificacionHilo], cx: &mut Context<Self>) {
        let mut refrescar = false;
        for n in tanda {
            refrescar |= n.cambia_estado_hilo();
            if let Some(vista) = self.hilos.get(&n.hilo()) {
                vista.update(cx, |v, cx| v.aplicar(n, cx));
            }
        }
        if refrescar
            && let Contenido::Modelo { barra, almacen } = &mut self.contenido
            && let Ok(a) = almacen.lock()
        {
            barra.actualizar(a.estado());
        }
        cx.notify();
    }

    /// Carga el hilo desde SQLite la primera vez que se abre; no inicia agentes.
    fn abrir_hilo(&mut self, id: HiloId, window: &mut Window, cx: &mut Context<Self>) {
        self.error_hilo = None;
        if self.hilos.contains_key(&id) {
            return;
        }
        let (Contenido::Modelo { almacen, .. }, Some(puente)) = (&self.contenido, &self.puente)
        else {
            return;
        };
        let cargado = match almacen.lock() {
            Ok(a) => ModeloHilo::cargar(&a, id).map_err(|e| e.to_string()),
            Err(_) => Err("el almacén quedó envenenado".to_owned()),
        };
        match cargado {
            Ok(modelo) => {
                let puente = puente.clone();
                let paleta = self.paleta(window);
                let vista = cx.new(|cx| VistaHilo::nueva(modelo, puente, paleta, cx));
                self.hilos.insert(id, vista);
            }
            Err(e) => self.error_hilo = Some(e),
        }
    }

    fn vista_seleccionada(&self) -> Option<&Entity<VistaHilo>> {
        let id = self.modelo()?.seleccionado()?;
        self.hilos.get(&id)
    }

    fn enfocar_composer_actual(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(vista) = self.vista_seleccionada() {
            let foco = vista.read(cx).foco_composer(cx);
            window.focus(&foco);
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

    fn activar(&mut self, _: &Activar, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.modelo_mut().and_then(ModeloBarra::activar) else {
            return;
        };
        self.abrir_hilo(id, window, cx);
        self.enfocar_composer_actual(window, cx);
        cx.notify();
    }

    fn alternar_tema(&mut self, _: &AlternarTema, window: &mut Window, cx: &mut Context<Self>) {
        self.tema.alternar(Self::apariencia_sistema(window));
        cx.notify();
    }

    fn enfocar_barra(&mut self, _: &EnfocarBarra, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.foco);
        cx.notify();
    }

    fn escapar(&mut self, _: &Escapar, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.foco);
        cx.notify();
    }

    fn enfocar_composer(
        &mut self,
        _: &EnfocarComposer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enfocar_composer_actual(window, cx);
    }

    fn siguiente_foco(&mut self, _: &SiguienteFoco, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    fn anterior_foco(&mut self, _: &AnteriorFoco, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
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

    fn barra(
        &self,
        p: &Paleta,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let enfocada = self.foco.is_focused(window);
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
            Contenido::Modelo { barra, .. } if !barra.esta_vacio() => barra,
            Contenido::Modelo { .. } => {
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
                    // El borde del cursor solo se marca con la barra enfocada.
                    let es_cursor = enfocada && modelo.cursor() == Some(id);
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
                            this.abrir_hilo(id, window, cx);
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

    fn panel(&self, p: &Paleta, cx: &mut Context<Self>) -> gpui::Div {
        let panel = div().flex_1().h_full().min_w_0().bg(p.fondo);
        let modelo = match &self.contenido {
            Contenido::Error(texto) => {
                return panel.child(Self::mensaje_centrado(
                    p,
                    "No se pudo abrir el almacén",
                    texto,
                ));
            }
            Contenido::Modelo { barra, .. } => barra,
        };
        if modelo.esta_vacio() {
            return panel.child(Self::mensaje_centrado(
                p,
                "Aún no hay proyectos",
                "Cuando existan, aparecerán en la barra lateral.",
            ));
        }
        if let Some(error) = &self.error_hilo {
            return panel.child(Self::mensaje_centrado(p, "No se pudo abrir el hilo", error));
        }
        match self.vista_seleccionada() {
            Some(vista) => {
                let paleta = *p;
                vista.update(cx, |v, cx| v.fijar_paleta(paleta, cx));
                panel.child(vista.clone())
            }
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
        let p = self.paleta(window);
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(p.fondo)
            .text_color(p.texto)
            .on_action(cx.listener(Self::alternar_tema))
            .on_action(cx.listener(Self::enfocar_barra))
            .on_action(cx.listener(Self::enfocar_composer))
            .on_action(cx.listener(Self::escapar))
            .on_action(cx.listener(Self::siguiente_foco))
            .on_action(cx.listener(Self::anterior_foco))
            .child(self.barra(&p, window, cx))
            .child(self.panel(&p, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Luminancia relativa segun WCAG 2.x.
    fn luminancia(c: Rgba) -> f32 {
        let canal = |v: f32| {
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * canal(c.r) + 0.7152 * canal(c.g) + 0.0722 * canal(c.b)
    }

    fn contraste(a: Rgba, b: Rgba) -> f32 {
        let (la, lb) = (luminancia(a), luminancia(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn texto_y_encabezados_menores_cumplen_aa_en_ambos_temas() {
        for apariencia in [Apariencia::Claro, Apariencia::Oscuro] {
            let p = Paleta::de(apariencia);
            for (nombre, color) in [("texto", p.texto), ("secundario", p.secundario)] {
                let ratio = contraste(color, p.fondo);
                assert!(ratio >= 4.5, "{nombre} en {apariencia:?}: {ratio:.2}");
            }
        }
    }
}
