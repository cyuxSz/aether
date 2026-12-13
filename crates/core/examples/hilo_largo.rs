//! Compara abrir un hilo de 5 000 mensajes con `mensajes_de_hilo` (todo el
//! historial) y con `pagina_mensajes` (pagina reciente, sin el cuerpo de las
//! salidas de herramientas). Cada medicion corre en un proceso aparte.
//!
//! `cargo run --release -p aether-core --example hilo_largo [-- --bd <ruta>]`

#[path = "comun/medicion.rs"]
mod medicion;

use aether_core::almacen::Almacen;
use medicion::{
    Args, BdSintetica, hilo_de, imprimir_tabla, leer_args, medir, medir_en_hijo, medir_vieja,
};

/// Mensajes de la primera pagina que pide la vista del hilo.
const PAGINA: usize = 50;

fn main() {
    match leer_args() {
        Args::Hijo { modo, ruta } => {
            let m = match modo.as_str() {
                "vieja" => medir_vieja(&ruta),
                "nueva" => {
                    let almacen = Almacen::abrir(&ruta).expect("abrir bd");
                    let hilo = hilo_de(&almacen);
                    medir(
                        "pagina_mensajes",
                        || almacen.pagina_mensajes(hilo, None, PAGINA).expect("pagina"),
                        |p| {
                            (
                                p.mensajes.len(),
                                p.mensajes
                                    .iter()
                                    .map(|x| x.mensaje.contenido.len() as u64)
                                    .sum(),
                            )
                        },
                    )
                }
                otro => panic!("modo desconocido: {otro}"),
            };
            println!("{}", m.a_linea());
        }
        Args::Padre { bd } => {
            let bd = BdSintetica::preparar(bd);
            let vieja = medir_en_hijo("vieja", &bd.ruta);
            let nueva = medir_en_hijo("nueva", &bd.ruta);
            imprimir_tabla(&bd.ruta, &[vieja, nueva]);
        }
    }
}
