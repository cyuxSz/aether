//! Mide abrir un hilo de 5 000 mensajes con `mensajes_de_hilo` (todo el
//! historial). Solo usa API que ya existia, para comparar contra versiones
//! anteriores del almacen.
//!
//! `cargo run --release -p aether-core --example hilo_largo_vieja [-- --bd <ruta>]`

#[path = "comun/medicion.rs"]
mod medicion;

use medicion::{Args, BdSintetica, imprimir_tabla, leer_args, medir_en_hijo, medir_vieja};

fn main() {
    match leer_args() {
        Args::Hijo { modo, ruta } => {
            assert_eq!(modo, "vieja", "modo desconocido");
            println!("{}", medir_vieja(&ruta).a_linea());
        }
        Args::Padre { bd } => {
            let bd = BdSintetica::preparar(bd);
            let vieja = medir_en_hijo("vieja", &bd.ruta);
            imprimir_tabla(&bd.ruta, &[vieja]);
        }
    }
}
