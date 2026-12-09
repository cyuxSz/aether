//! El composer edita y se mueve por grafemas completos, no por caracteres sueltos.

use aether_app::modelo_hilo::ComposerEstado;

/// Familia unida con ZWJ: hombre, mujer y niña.
const FAMILIA: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
/// Bandera de España: dos indicadores regionales.
const BANDERA: &str = "\u{1F1EA}\u{1F1F8}";
/// "e" seguida de un acento agudo combinado.
const E_ACENTO: &str = "e\u{0301}";

fn composer(texto: &str) -> ComposerEstado {
    let mut c = ComposerEstado::default();
    c.insertar(texto);
    c
}

#[test]
fn retroceso_borra_el_emoji_zwj_entero() {
    let mut c = composer(&format!("a{FAMILIA}"));
    c.borrar_atras();
    assert_eq!(c.texto(), "a");
    assert_eq!(c.cursor(), 1);
}

#[test]
fn retroceso_borra_bandera_y_letra_con_acento_combinado() {
    let mut c = composer(&format!("x{BANDERA}{E_ACENTO}"));
    c.borrar_atras();
    assert_eq!(c.texto(), format!("x{BANDERA}"));
    c.borrar_atras();
    assert_eq!(c.texto(), "x");
}

#[test]
fn suprimir_borra_el_emoji_zwj_entero() {
    let mut c = composer(&format!("{FAMILIA}b"));
    c.mover_inicio_linea();
    c.borrar_adelante();
    assert_eq!(c.texto(), "b");
    assert_eq!(c.cursor(), 0);
}

#[test]
fn flechas_saltan_el_grafema_completo() {
    let texto = format!("a{FAMILIA}b");
    let mut c = composer(&texto);
    c.mover_izquierda();
    assert_eq!(c.cursor(), texto.len() - 1);
    c.mover_izquierda();
    assert_eq!(c.cursor(), 1);
    c.mover_derecha();
    assert_eq!(c.cursor(), texto.len() - 1);
}

#[test]
fn retorno_de_carro_y_salto_son_un_solo_paso() {
    let mut c = composer("a\r\nb");
    c.mover_izquierda();
    c.mover_izquierda();
    assert_eq!(c.cursor(), 1);
    c.mover_derecha();
    assert_eq!(c.cursor(), 3);
}

#[test]
fn arriba_y_abajo_cuentan_la_columna_en_grafemas() {
    let mut c = composer(&format!("{FAMILIA}xy\nabc"));
    // Cursor tras "ab": columna 2.
    c.mover_izquierda();
    c.mover_arriba();
    assert_eq!(c.cursor(), FAMILIA.len() + 1);
    c.mover_abajo();
    assert_eq!(c.cursor(), c.texto().len() - 1);
}

#[test]
fn fin_de_linea_no_parte_el_retorno_de_carro() {
    let mut c = composer("a\r\nxyz");
    c.mover_inicio_linea();
    c.mover_arriba();
    c.mover_fin_linea();
    assert_eq!(c.cursor(), 1);
    c.mover_abajo();
    assert_eq!(c.cursor(), 4);
}
