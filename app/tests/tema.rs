//! Tests de la preferencia de tema: seguir al sistema y alternar a mano.

use aether_app::tema::{Apariencia, Tema};

#[test]
fn por_defecto_sigue_al_sistema() {
    let tema = Tema::default();
    assert_eq!(tema.efectiva(Apariencia::Claro), Apariencia::Claro);
    assert_eq!(tema.efectiva(Apariencia::Oscuro), Apariencia::Oscuro);
}

#[test]
fn alternar_fuerza_la_apariencia_contraria() {
    let mut tema = Tema::default();
    tema.alternar(Apariencia::Claro);
    assert_eq!(tema.efectiva(Apariencia::Claro), Apariencia::Oscuro);
}

#[test]
fn la_apariencia_forzada_ignora_cambios_del_sistema() {
    let mut tema = Tema::default();
    tema.alternar(Apariencia::Claro);
    assert_eq!(tema.efectiva(Apariencia::Oscuro), Apariencia::Oscuro);
}

#[test]
fn alternar_dos_veces_vuelve_a_seguir_al_sistema() {
    let mut tema = Tema::default();
    tema.alternar(Apariencia::Oscuro);
    tema.alternar(Apariencia::Oscuro);
    assert_eq!(tema, Tema::default());
    assert_eq!(tema.efectiva(Apariencia::Claro), Apariencia::Claro);
}
