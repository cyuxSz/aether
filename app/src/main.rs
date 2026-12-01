#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod vista;

use aether_app::modelo_barra::ModeloBarra;
use aether_app::rutas::{crear_directorio, ruta_almacen};
use aether_core::almacen::Almacen;
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions,
    px, size,
};

use vista::{Abajo, Activar, AlternarTema, Arriba, Contenido, Vista};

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
    match Almacen::abrir(&ruta) {
        Ok(almacen) => Contenido::Modelo(ModeloBarra::desde_estado(almacen.estado())),
        Err(e) => Contenido::Error(format!("No se pudo abrir {}: {e}", ruta.display())),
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
        ]);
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
