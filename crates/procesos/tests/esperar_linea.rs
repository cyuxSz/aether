//! Espera de salida del subproceso que se puede cancelar sin perder lineas.

use std::future::Future;
use std::time::Duration;

use aether_procesos::{Linea, Spec, lanzar};
use serde_json::json;

const ECO: &str = env!("CARGO_BIN_EXE_eco_prueba");

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), f)
        .await
        .expect("tiempo agotado")
}

#[tokio::test]
async fn esperar_linea_cancelada_no_consume_nada_y_luego_entrega_en_orden() {
    let mut p = lanzar(Spec::new(ECO).arg("eco")).expect("lanzar");

    // Sin salida, la espera se cancela por plazo varias veces.
    for _ in 0..3 {
        assert!(
            tokio::time::timeout(Duration::from_millis(30), p.esperar_linea())
                .await
                .is_err()
        );
    }

    p.escribir_json(&json!({"n": 1})).await.expect("escribir");
    p.escribir_json(&json!({"n": 2})).await.expect("escribir");
    con_limite(p.esperar_linea()).await;
    // Esperar de nuevo no consume la linea ya lista.
    con_limite(p.esperar_linea()).await;

    // Tras la espera, la siguiente linea esta disponible sin esperar salida nueva.
    let primera = tokio::time::timeout(Duration::from_millis(200), p.siguiente_linea())
        .await
        .expect("la linea ya estaba lista");
    assert!(matches!(primera, Some(Linea::Json(v)) if v == json!({"n": 1})));
    let segunda = con_limite(p.siguiente_linea()).await;
    assert!(matches!(segunda, Some(Linea::Json(v)) if v == json!({"n": 2})));

    // Al cerrar stdin el eco termina: la espera vuelve y luego llega el fin.
    p.cerrar_stdin().await.expect("cerrar stdin");
    con_limite(p.esperar_linea()).await;
    assert!(con_limite(p.siguiente_linea()).await.is_none());
    let _ = con_limite(p.esperar()).await;
}
