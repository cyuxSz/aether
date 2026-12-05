#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod composer;
mod vista;
mod vista_hilo;

use std::sync::{Arc, Mutex};

use aether_app::instancia::registrar_instancia;
use aether_app::modelo_barra::ModeloBarra;
use aether_app::rutas::{crear_directorio, ruta_almacen};
use aether_core::almacen::Almacen;
use aether_core::dominio::Instante;
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions,
    px, size,
};

use composer::{
    AbajoTexto, ArribaTexto, Borrar, Copiar, Cortar, Derecha, Enviar, Fin, Inicio, Izquierda,
    Pegar, SaltoLinea, SeleccionarTodo, Suprimir,
};
use vista::{
    Abajo, Activar, AlternarTema, AnteriorFoco, Arriba, Contenido, EnfocarBarra, EnfocarComposer,
    SiguienteFoco, Vista,
};
use vista_hilo::{Denegar, Escapar, Permitir, Pulsar};

/// Candado de instancia: vive todo el proceso (la clausura de `run` se consume
/// al terminar el arranque).
static CANDADO: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

/// Abre el almacen del usuario y arma el modelo de la barra, o el texto del error.
fn cargar() -> Contenido {
    let Some(ruta) = ruta_almacen(|nombre| std::env::var_os(nombre)) else {
        return Contenido::Error("No se pudo ubicar el directorio de datos del usuario.".into());
    };
    if let Some(dir) = ruta.parent()
        && let Err(e) = crear_directorio(dir)
    {
        return Contenido::Error(format!("No se pudo crear {}: {e}", dir.display()));
    }
    let mut almacen = match Almacen::abrir(&ruta) {
        Ok(almacen) => almacen,
        Err(e) => return Contenido::Error(format!("No se pudo abrir {}: {e}", ruta.display())),
    };
    // Los turnos que quedaron activos tras un cierre inesperado ya no tienen
    // agente detras: se cierran como interrumpidos para liberar sus hilos.
    // Solo si no hay otra instancia viva sobre la misma base de datos.
    let registro = registrar_instancia(&ruta, || {
        almacen
            .recuperar_turnos_colgados(Instante::ahora())
            .map(drop)
    });
    match registro {
        Ok((candado, _)) => {
            if let Some(f) = candado {
                let _ = CANDADO.set(f);
            }
        }
        Err(e) => {
            return Contenido::Error(format!(
                "No se pudieron recuperar los turnos de {}: {e}",
                ruta.display()
            ));
        }
    }
    Contenido::Modelo {
        barra: ModeloBarra::desde_estado(almacen.estado()),
        almacen: Arc::new(Mutex::new(almacen)),
    }
}

fn main() {
    let contenido = cargar();
    Application::new().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("up", Arriba, Some("Barra")),
            KeyBinding::new("down", Abajo, Some("Barra")),
            KeyBinding::new("enter", Activar, Some("Barra")),
            KeyBinding::new("secondary-shift-t", AlternarTema, None),
            KeyBinding::new("secondary-1", EnfocarBarra, None),
            KeyBinding::new("secondary-2", EnfocarComposer, None),
            KeyBinding::new("tab", SiguienteFoco, None),
            KeyBinding::new("shift-tab", AnteriorFoco, None),
            KeyBinding::new("escape", Escapar, Some("Hilo")),
            KeyBinding::new("secondary-enter", Permitir, Some("Hilo")),
            KeyBinding::new("secondary-backspace", Denegar, Some("Hilo")),
            KeyBinding::new("enter", Pulsar, Some("Boton")),
            KeyBinding::new("space", Pulsar, Some("Boton")),
            KeyBinding::new("enter", Enviar, Some("Composer")),
            KeyBinding::new("shift-enter", SaltoLinea, Some("Composer")),
            KeyBinding::new("backspace", Borrar, Some("Composer")),
            KeyBinding::new("delete", Suprimir, Some("Composer")),
            KeyBinding::new("left", Izquierda, Some("Composer")),
            KeyBinding::new("right", Derecha, Some("Composer")),
            KeyBinding::new("up", ArribaTexto, Some("Composer")),
            KeyBinding::new("down", AbajoTexto, Some("Composer")),
            KeyBinding::new("home", Inicio, Some("Composer")),
            KeyBinding::new("end", Fin, Some("Composer")),
            KeyBinding::new("secondary-a", SeleccionarTodo, Some("Composer")),
            KeyBinding::new("secondary-v", Pegar, Some("Composer")),
            KeyBinding::new("secondary-c", Copiar, Some("Composer")),
            KeyBinding::new("secondary-x", Cortar, Some("Composer")),
        ]);
        // Cerrar la ultima ventana termina la app y apaga las sesiones del agente.
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let opciones = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(800.0), px(500.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Aether".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let ventana = cx.open_window(opciones, |window, cx| {
            let vista = cx.new(|cx| Vista::nueva(contenido, window, cx));
            window.focus(vista.read(cx).foco());
            vista
        });
        if ventana.is_err() {
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}
