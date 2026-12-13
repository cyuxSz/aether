//! Prueba manual del almacén real del sistema (Credential Manager en
//! Windows, Keychain en macOS, Secret Service en Linux). Ejecutar a mano en
//! cada SO con:
//!
//! `cargo test -p aether-secretos --test sistema -- --ignored`

use aether_secretos::{
    AlmacenSecretos, AlmacenSistema, Ambito, ClaveSecreto, ErrorSecretos, NombreSecreto, Secreto,
};

#[test]
#[ignore = "usa el almacén de credenciales real del sistema"]
fn ciclo_completo_en_el_almacen_del_sistema() {
    let almacen = match AlmacenSistema::abrir() {
        Ok(a) => a,
        Err(ErrorSecretos::NoDisponible(motivo)) => {
            panic!("almacén del sistema no disponible: {motivo}")
        }
        Err(e) => panic!("error inesperado: {e}"),
    };

    let nombre = NombreSecreto::new(&format!("prueba_{}", std::process::id())).unwrap();
    let clave = ClaveSecreto::new(Ambito::Global, nombre.clone());
    let valor = "valor-de-prueba-manual";

    almacen
        .guardar(&clave, &Secreto::nuevo(valor).unwrap())
        .expect("guarda");
    let resultado = (|| {
        assert_eq!(almacen.leer_valor(&clave)?.exponer(), valor);
        assert!(almacen.listar(&Ambito::Global)?.contains(&nombre));

        almacen.guardar(&clave, &Secreto::nuevo("otro-valor").unwrap())?;
        assert_eq!(almacen.leer_valor(&clave)?.exponer(), "otro-valor");
        Ok::<_, ErrorSecretos>(())
    })();

    let borrado = almacen.borrar(&clave);
    resultado.expect("ciclo de lectura");
    assert!(borrado.expect("borra"));
    assert!(!almacen.borrar(&clave).expect("borrar de nuevo"));
    assert!(!almacen.listar(&Ambito::Global).unwrap().contains(&nombre));
    assert!(matches!(
        almacen.leer_valor(&clave),
        Err(ErrorSecretos::NoEncontrado(_))
    ));
}
