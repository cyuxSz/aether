//! Tests del modelo de la barra lateral: filas, orden, seleccion y teclado.

use aether_app::modelo_barra::{Fila, ModeloBarra};
use aether_core::dominio::{EstadoHilo, Instante};
use aether_core::ids::{HiloId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, Estado, aplicar, decidir};

const T0: Instante = Instante(1_700_000_000_000);

fn ejecutar(estado: &mut Estado, comando: Comando) {
    let eventos = decidir(estado, &comando, T0).expect("comando valido");
    for evento in &eventos {
        aplicar(estado, evento);
    }
}

fn proyecto(estado: &mut Estado, nombre: &str) -> ProyectoId {
    let id = ProyectoId::nuevo();
    ejecutar(
        estado,
        Comando::CrearProyecto {
            id,
            nombre: nombre.into(),
            ruta: format!("C:/proyectos/{nombre}"),
        },
    );
    id
}

fn hilo(estado: &mut Estado, proyecto: ProyectoId, titulo: &str) -> HiloId {
    let id = HiloId::nuevo();
    ejecutar(
        estado,
        Comando::CrearHilo {
            id,
            proyecto,
            titulo: titulo.into(),
            proveedor: "claude".into(),
        },
    );
    id
}

fn ocupar(estado: &mut Estado, hilo: HiloId) {
    ejecutar(
        estado,
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
    );
}

/// Texto de cada fila para comparar el orden completo de un vistazo.
fn textos(modelo: &ModeloBarra) -> Vec<String> {
    modelo
        .filas()
        .iter()
        .map(|f| match f {
            Fila::Proyecto { nombre, .. } => format!("P {nombre}"),
            Fila::Hilo { titulo, .. } => format!("  H {titulo}"),
        })
        .collect()
}

/// Dos proyectos: "beta" con dos hilos (h1 creado antes que h2) y "Alfa" con uno.
fn ejemplo() -> (Estado, HiloId, HiloId, HiloId) {
    let mut estado = Estado::default();
    let beta = proyecto(&mut estado, "beta");
    let alfa = proyecto(&mut estado, "Alfa");
    let h1 = hilo(&mut estado, beta, "primero");
    let h2 = hilo(&mut estado, beta, "segundo");
    let h3 = hilo(&mut estado, alfa, "unico");
    (estado, h1, h2, h3)
}

#[test]
fn estado_vacio_no_tiene_filas_ni_seleccion() {
    let modelo = ModeloBarra::desde_estado(&Estado::default());
    assert!(modelo.esta_vacio());
    assert!(modelo.filas().is_empty());
    assert_eq!(modelo.cursor(), None);
    assert_eq!(modelo.indice_cursor(), None);
    assert_eq!(modelo.seleccionado(), None);
    assert_eq!(modelo.titulo_seleccionado(), None);
}

#[test]
fn proyecto_sin_hilos_no_esta_vacio_y_aparece_como_encabezado() {
    let mut estado = Estado::default();
    let id = proyecto(&mut estado, "solo");
    let modelo = ModeloBarra::desde_estado(&estado);
    assert!(!modelo.esta_vacio());
    assert_eq!(
        modelo.filas(),
        &[Fila::Proyecto {
            id,
            nombre: "solo".into()
        }]
    );
    assert_eq!(modelo.cursor(), None);
}

#[test]
fn proyectos_por_nombre_sin_distinguir_mayusculas_e_hilos_recientes_primero() {
    let (estado, ..) = ejemplo();
    let modelo = ModeloBarra::desde_estado(&estado);
    assert_eq!(
        textos(&modelo),
        vec![
            "P Alfa",
            "  H unico",
            "P beta",
            "  H segundo",
            "  H primero"
        ]
    );
}

#[test]
fn las_filas_de_hilo_llevan_su_estado() {
    let (mut estado, h1, h2, _) = ejemplo();
    ocupar(&mut estado, h2);
    let modelo = ModeloBarra::desde_estado(&estado);
    let estado_de = |buscado: HiloId| {
        modelo.filas().iter().find_map(|f| match f {
            Fila::Hilo { id, estado, .. } if *id == buscado => Some(*estado),
            _ => None,
        })
    };
    assert_eq!(estado_de(h1), Some(EstadoHilo::Inactivo));
    assert_eq!(estado_de(h2), Some(EstadoHilo::Ocupado));
}

#[test]
fn al_abrir_el_cursor_esta_en_el_primer_hilo_y_nada_seleccionado() {
    let (estado, _, _, h3) = ejemplo();
    let modelo = ModeloBarra::desde_estado(&estado);
    assert_eq!(modelo.cursor(), Some(h3));
    assert_eq!(modelo.seleccionado(), None);
    assert_eq!(modelo.titulo_seleccionado(), None);
}

#[test]
fn abajo_y_arriba_recorren_solo_hilos_sin_dar_la_vuelta() {
    let (estado, h1, h2, h3) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);

    modelo.mover_abajo();
    assert_eq!(modelo.cursor(), Some(h2), "salta el encabezado de beta");
    modelo.mover_abajo();
    assert_eq!(modelo.cursor(), Some(h1));
    modelo.mover_abajo();
    assert_eq!(modelo.cursor(), Some(h1), "en el ultimo hilo se queda");

    modelo.mover_arriba();
    assert_eq!(modelo.cursor(), Some(h2));
    modelo.mover_arriba();
    assert_eq!(modelo.cursor(), Some(h3));
    modelo.mover_arriba();
    assert_eq!(modelo.cursor(), Some(h3), "en el primer hilo se queda");
}

#[test]
fn mover_no_cambia_la_seleccion() {
    let (estado, _, h2, h3) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    assert_eq!(modelo.activar(), Some(h3));
    modelo.mover_abajo();
    assert_eq!(modelo.cursor(), Some(h2));
    assert_eq!(modelo.seleccionado(), Some(h3));
}

#[test]
fn activar_selecciona_el_hilo_del_cursor_y_expone_su_titulo() {
    let (estado, _, h2, _) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    modelo.mover_abajo();
    assert_eq!(modelo.activar(), Some(h2));
    assert_eq!(modelo.seleccionado(), Some(h2));
    assert_eq!(modelo.titulo_seleccionado(), Some("segundo"));
}

#[test]
fn sin_hilos_mover_y_activar_no_hacen_nada() {
    let mut estado = Estado::default();
    proyecto(&mut estado, "solo");
    let mut modelo = ModeloBarra::desde_estado(&estado);
    modelo.mover_abajo();
    modelo.mover_arriba();
    assert_eq!(modelo.cursor(), None);
    assert_eq!(modelo.activar(), None);
    assert_eq!(modelo.seleccionado(), None);
}

#[test]
fn seleccionar_con_clic_mueve_cursor_y_seleccion() {
    let (estado, h1, ..) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    assert!(modelo.seleccionar(h1));
    assert_eq!(modelo.cursor(), Some(h1));
    assert_eq!(modelo.seleccionado(), Some(h1));
    assert_eq!(modelo.titulo_seleccionado(), Some("primero"));
}

#[test]
fn seleccionar_un_hilo_inexistente_no_cambia_nada() {
    let (estado, _, _, h3) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    assert!(!modelo.seleccionar(HiloId::nuevo()));
    assert_eq!(modelo.cursor(), Some(h3));
    assert_eq!(modelo.seleccionado(), None);
}

#[test]
fn actualizar_conserva_cursor_y_seleccion_y_refleja_cambios() {
    let (mut estado, h1, h2, _) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    modelo.seleccionar(h1);
    modelo.mover_arriba();
    assert_eq!(modelo.cursor(), Some(h2));

    ocupar(&mut estado, h1);
    let beta = estado.hilo(h1).map(|h| h.proyecto).expect("existe");
    let h4 = hilo(&mut estado, beta, "tercero");
    modelo.actualizar(&estado);

    assert_eq!(modelo.cursor(), Some(h2));
    assert_eq!(modelo.seleccionado(), Some(h1));
    assert!(modelo.filas().iter().any(|f| matches!(
        f,
        Fila::Hilo { id, estado: EstadoHilo::Ocupado, .. } if *id == h1
    )));
    assert!(
        modelo
            .filas()
            .iter()
            .any(|f| matches!(f, Fila::Hilo { id, .. } if *id == h4))
    );
}

#[test]
fn actualizar_desde_vacio_coloca_el_cursor_en_el_primer_hilo() {
    let mut estado = Estado::default();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    assert_eq!(modelo.cursor(), None);

    let p = proyecto(&mut estado, "nuevo");
    let h = hilo(&mut estado, p, "inicial");
    modelo.actualizar(&estado);

    assert!(!modelo.esta_vacio());
    assert_eq!(modelo.cursor(), Some(h));
    assert_eq!(modelo.seleccionado(), None);
}

#[test]
fn actualizar_sin_los_hilos_previos_limpia_la_seleccion_y_reubica_el_cursor() {
    let (estado, h1, ..) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    modelo.seleccionar(h1);

    let mut otro = Estado::default();
    let p = proyecto(&mut otro, "otro");
    let h = hilo(&mut otro, p, "nuevo");
    modelo.actualizar(&otro);

    assert_eq!(modelo.seleccionado(), None);
    assert_eq!(modelo.titulo_seleccionado(), None);
    assert_eq!(modelo.cursor(), Some(h), "vuelve al primer hilo disponible");
}

#[test]
fn indice_del_cursor_apunta_a_su_fila() {
    let (estado, _, h2, _) = ejemplo();
    let mut modelo = ModeloBarra::desde_estado(&estado);
    modelo.mover_abajo();
    let indice = modelo.indice_cursor().expect("hay cursor");
    assert!(matches!(modelo.filas()[indice], Fila::Hilo { id, .. } if id == h2));
}
