//! Topes de memoria del texto que llega del agente en streaming.

use aether_app::modelo_hilo::{ElementoHilo, MAX_BYTES_EN_VIVO, ModeloHilo};
use aether_core::almacen::Almacen;
use aether_core::dominio::{Instante, Rol};
use aether_core::ids::{HiloId, ProyectoId};
use aether_core::orquestador::Comando;
use aether_motor::EventoMotor;
use aether_proveedores::agente::EventoAgente;

const T0: Instante = Instante(1_700_000_000_000);

fn modelo_vacio() -> ModeloHilo {
    let mut almacen = Almacen::en_memoria().expect("almacen");
    let proyecto = ProyectoId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: proyecto,
                nombre: "demo".into(),
                ruta: "proyectos/demo".into(),
            },
            T0,
        )
        .expect("proyecto");
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "Hilo".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .expect("hilo");
    ModeloHilo::cargar(&almacen, hilo).expect("cargar")
}

fn parcial(texto: &str) -> EventoMotor {
    EventoMotor::Agente(EventoAgente::TextoParcial {
        texto: texto.into(),
    })
}

fn contenido_en_vivo(modelo: &ModeloHilo) -> String {
    match modelo.elemento(modelo.elementos_len() - 1) {
        Some(ElementoHilo::Mensaje {
            rol: Rol::Asistente,
            contenido,
            ..
        }) => contenido.clone(),
        otro => panic!("se esperaba el mensaje del asistente: {otro:?}"),
    }
}

#[test]
fn el_texto_parcial_acumulado_tiene_tope_y_respeta_utf8() {
    let mut modelo = modelo_vacio();
    modelo.marcar_envio_iniciado("hola");
    modelo.marcar_turno_corriendo();
    // Trozos impares de caracteres de dos bytes: el corte cae dentro de uno.
    let trozo = format!("x{}", "ñ".repeat(32 * 1024));
    let mut enviado = 0;
    while enviado < MAX_BYTES_EN_VIVO * 3 {
        modelo.aplicar_evento(parcial(&trozo));
        enviado += trozo.len();
    }
    let contenido = contenido_en_vivo(&modelo);
    assert!(
        contenido.len() <= MAX_BYTES_EN_VIVO + '…'.len_utf8(),
        "{} bytes",
        contenido.len()
    );
    assert!(contenido.len() >= MAX_BYTES_EN_VIVO / 2);
    assert!(contenido.ends_with('…'));

    // Lo que llega despues del tope no vuelve a crecer ni repite la marca.
    modelo.aplicar_evento(parcial("mas texto"));
    assert_eq!(contenido_en_vivo(&modelo), contenido);
}

#[test]
fn por_debajo_del_tope_el_texto_parcial_no_cambia() {
    let mut modelo = modelo_vacio();
    modelo.marcar_envio_iniciado("hola");
    modelo.marcar_turno_corriendo();
    for trozo in ["Hola", ", ñandú ", "🙂"] {
        modelo.aplicar_evento(parcial(trozo));
    }
    assert_eq!(contenido_en_vivo(&modelo), "Hola, ñandú 🙂");
}
