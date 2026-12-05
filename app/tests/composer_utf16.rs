//! Conversion entre offsets en bytes y en UTF-16 del composer con texto multibyte.

use aether_app::modelo_hilo::ComposerEstado;

fn composer(texto: &str) -> ComposerEstado {
    let mut c = ComposerEstado::default();
    c.insertar(texto);
    c
}

#[test]
fn a_utf16_no_falla_en_ningun_byte_y_redondea_hacia_atras() {
    let texto = "añ🙂é\nx";
    let c = composer(texto);
    for i in 0..=texto.len() + 4 {
        let esperado = {
            let mut j = i.min(texto.len());
            while !texto.is_char_boundary(j) {
                j -= 1;
            }
            texto[..j].encode_utf16().count()
        };
        assert_eq!(c.a_utf16(i), esperado, "byte {i}");
    }
}

#[test]
fn desde_utf16_cae_siempre_en_limite_de_caracter() {
    let texto = "añ🙂é\nx";
    let c = composer(texto);
    let total = texto.encode_utf16().count();
    for u in 0..=total + 3 {
        let i = c.desde_utf16(u);
        assert!(i <= texto.len(), "utf16 {u} -> {i}");
        assert!(texto.is_char_boundary(i), "utf16 {u} -> {i}");
    }
    assert_eq!(c.desde_utf16(0), 0);
    assert_eq!(c.desde_utf16(total), texto.len());
}

#[test]
fn ida_y_vuelta_utf16_conserva_los_limites() {
    let texto = "ñ🙂 e\u{301} 👨\u{200D}👩";
    let c = composer(texto);
    for (i, _) in texto.char_indices() {
        assert_eq!(c.desde_utf16(c.a_utf16(i)), i, "byte {i}");
    }
    assert_eq!(c.desde_utf16(c.a_utf16(texto.len())), texto.len());
}
