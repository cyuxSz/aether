//! Tests de integración del runner de procesos (lote L2).
//! Usan el binario auxiliar `eco_prueba` (src/bin/eco_prueba.rs).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_procesos::{CAPACIDAD_STDERR_DEFECTO, Linea, Proceso, Spec, lanzar};
use serde_json::{Value, json};

const ECO: &str = env!("CARGO_BIN_EXE_eco_prueba");

fn spec(args: &[&str]) -> Spec {
    Spec::new(ECO).args(args.iter().copied())
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), f)
        .await
        .expect("tiempo agotado")
}

async fn siguiente_json(p: &mut Proceso) -> Value {
    match con_limite(p.siguiente_linea()).await {
        Some(Linea::Json(v)) => v,
        otra => panic!("se esperaba JSON, llegó {otra:?}"),
    }
}

fn ruta_latido(nombre: &str) -> PathBuf {
    let ruta =
        std::env::temp_dir().join(format!("aether_latido_{}_{}", std::process::id(), nombre));
    let _ = std::fs::remove_file(&ruta);
    ruta
}

fn tam(ruta: &Path) -> u64 {
    std::fs::metadata(ruta).map(|m| m.len()).unwrap_or(0)
}

/// Espera a que el nieto empiece a escribir latidos.
async fn esperar_latido_vivo(ruta: &Path) {
    let inicio = Instant::now();
    while tam(ruta) < 3 {
        assert!(
            inicio.elapsed() < Duration::from_secs(15),
            "el nieto nunca empezó a latir"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Comprueba que el archivo de latidos dejó de crecer (el nieto ya no existe).
async fn assert_latido_detenido(ruta: &Path) {
    tokio::time::sleep(Duration::from_millis(400)).await;
    let a = tam(ruta);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let b = tam(ruta);
    let _ = std::fs::remove_file(ruta);
    assert_eq!(a, b, "el nieto sigue vivo: el archivo de latidos creció");
}

// Criterio 1: programa, args, cwd y entorno.
#[tokio::test]
async fn lanzar_programa_inexistente_falla() {
    let r = lanzar(Spec::new("aether_programa_que_no_existe_xyz"));
    assert!(r.is_err());
}

#[tokio::test]
async fn entorno_agregar_quitar_y_limpiar() {
    let mut p = lanzar(
        spec(&["env", "AETHER_PRUEBA", "PATH"])
            .env("AETHER_PRUEBA", "si")
            .quitar_env("PATH"),
    )
    .expect("lanzar");
    assert_eq!(
        siguiente_json(&mut p).await,
        json!({"AETHER_PRUEBA": "si", "PATH": null})
    );
    con_limite(p.esperar()).await.expect("esperar");

    let mut p = lanzar(
        spec(&["env", "AETHER_LIMPIO", "PATH"])
            .limpiar_env()
            .env("AETHER_LIMPIO", "1"),
    )
    .expect("lanzar");
    assert_eq!(
        siguiente_json(&mut p).await,
        json!({"AETHER_LIMPIO": "1", "PATH": null})
    );
    con_limite(p.esperar()).await.expect("esperar");
}

#[tokio::test]
async fn directorio_de_trabajo() {
    let dir = std::env::temp_dir();
    let mut p = lanzar(spec(&["cwd"]).cwd(&dir)).expect("lanzar");
    let v = siguiente_json(&mut p).await;
    let cwd = PathBuf::from(v["cwd"].as_str().expect("cwd"));
    assert_eq!(
        cwd.canonicalize().expect("canonicalizar cwd"),
        dir.canonicalize().expect("canonicalizar temp")
    );
    con_limite(p.esperar()).await.expect("esperar");
}

// Criterio 2: NDJSON ida y vuelta.
#[tokio::test]
async fn eco_ndjson_ida_y_vuelta() {
    let mut p = lanzar(spec(&["eco"])).expect("lanzar");
    p.escribir_json(&json!({"hola": 1, "texto": "á\"b"}))
        .await
        .expect("escribir");
    assert_eq!(
        siguiente_json(&mut p).await,
        json!({"hola": 1, "texto": "á\"b"})
    );
    p.escribir_json(&json!([1, 2, 3])).await.expect("escribir");
    assert_eq!(siguiente_json(&mut p).await, json!([1, 2, 3]));

    p.cerrar_stdin().await.expect("cerrar stdin");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert_eq!(t.codigo, Some(0));
    assert!(t.exito());
    assert!(con_limite(p.siguiente_linea()).await.is_none());
}

// Criterio 2: líneas no JSON se conservan, en orden.
#[tokio::test]
async fn linea_no_json_se_conserva() {
    let mut p = lanzar(spec(&["mixto"])).expect("lanzar");
    con_limite(p.esperar()).await.expect("esperar");
    // Las líneas siguen disponibles tras la terminación.
    assert_eq!(siguiente_json(&mut p).await, json!({"a": 1}));
    match con_limite(p.siguiente_linea()).await {
        Some(Linea::Cruda(s)) => assert_eq!(s, "hola no json"),
        otra => panic!("se esperaba línea cruda, llegó {otra:?}"),
    }
    assert_eq!(siguiente_json(&mut p).await, json!({"b": 2}));
    assert!(con_limite(p.siguiente_linea()).await.is_none());
}

// Criterio 3: stderr en buffer circular acotado.
#[tokio::test]
async fn stderr_acotado_conserva_lo_ultimo() {
    assert_eq!(CAPACIDAD_STDERR_DEFECTO, 64 * 1024);
    let mut p = lanzar(spec(&["stderr", "200000"]).capacidad_stderr(1024)).expect("lanzar");
    con_limite(p.esperar()).await.expect("esperar");
    let err = p.stderr_reciente();
    assert!(err.len() <= 1024, "stderr ocupa {} bytes", err.len());
    assert!(
        err.len() >= 1000,
        "se perdió demasiado: {} bytes",
        err.len()
    );
    assert!(err.ends_with("FIN"), "falta el final de stderr");
}

// Criterio 4: código de salida y evento de terminación.
#[tokio::test]
async fn codigo_de_salida() {
    let mut p = lanzar(spec(&["salir", "7"])).expect("lanzar");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert_eq!(t.codigo, Some(7));
    assert_eq!(t.senal, None);
    assert!(!t.forzada);
    assert!(!t.exito());
}

#[tokio::test]
async fn evento_de_terminacion_sin_llamar_esperar() {
    let p = lanzar(spec(&["salir", "3"])).expect("lanzar");
    let mut rx = p.terminacion();
    let t = con_limite(rx.wait_for(Option::is_some))
        .await
        .expect("canal de terminación")
        .clone()
        .expect("terminación");
    assert_eq!(t.codigo, Some(3));
    assert!(!t.forzada);
}

// Criterio 5: cancelación amable.
#[tokio::test]
async fn cancelar_amable_cierra_stdin_y_espera() {
    let mut p = lanzar(spec(&["amable"]).plazo_amable(Duration::from_secs(10))).expect("lanzar");
    let inicio = Instant::now();
    let t = con_limite(p.cancelar()).await.expect("cancelar");
    assert!(
        inicio.elapsed() < Duration::from_secs(5),
        "no debió agotar el plazo"
    );
    assert!(!t.forzada);
    assert_eq!(t.codigo, Some(0));
    assert_eq!(siguiente_json(&mut p).await, json!({"adios": true}));
}

// Criterio 6: cancelación forzada tras el plazo.
#[tokio::test]
async fn cancelar_forzado_tras_plazo() {
    let mut p = lanzar(spec(&["terco"]).plazo_amable(Duration::from_millis(300))).expect("lanzar");
    let inicio = Instant::now();
    let t = con_limite(p.cancelar()).await.expect("cancelar");
    assert!(t.forzada);
    assert!(!t.exito());
    assert!(inicio.elapsed() >= Duration::from_millis(250));
    assert!(inicio.elapsed() < Duration::from_secs(5));
}

// Criterio 6: cancelar mata el árbol (hijo terco).
#[tokio::test]
async fn cancelar_mata_al_nieto_con_hijo_terco() {
    let ruta = ruta_latido("terco");
    let ruta_s = ruta.to_string_lossy().into_owned();
    let mut p = lanzar(spec(&["nieto", &ruta_s, "terco"]).plazo_amable(Duration::from_millis(300)))
        .expect("lanzar");
    let v = siguiente_json(&mut p).await;
    assert!(v["nieto"].is_u64());
    esperar_latido_vivo(&ruta).await;
    let t = con_limite(p.cancelar()).await.expect("cancelar");
    assert!(t.forzada);
    assert_latido_detenido(&ruta).await;
}

// Criterio 6: cancelar mata el árbol aunque el hijo salga amable.
#[tokio::test]
async fn cancelar_mata_al_nieto_con_hijo_amable() {
    let ruta = ruta_latido("amable");
    let ruta_s = ruta.to_string_lossy().into_owned();
    let mut p = lanzar(spec(&["nieto", &ruta_s, "amable"]).plazo_amable(Duration::from_secs(10)))
        .expect("lanzar");
    let _ = siguiente_json(&mut p).await;
    esperar_latido_vivo(&ruta).await;
    let t = con_limite(p.cancelar()).await.expect("cancelar");
    assert!(!t.forzada);
    assert_eq!(t.codigo, Some(0));
    assert_latido_detenido(&ruta).await;
}

// Criterio 7: soltar el Proceso mata el árbol.
#[tokio::test]
async fn soltar_proceso_mata_el_arbol() {
    let ruta = ruta_latido("drop");
    let ruta_s = ruta.to_string_lossy().into_owned();
    let mut p = lanzar(spec(&["nieto", &ruta_s, "terco"])).expect("lanzar");
    let _ = siguiente_json(&mut p).await;
    esperar_latido_vivo(&ruta).await;
    drop(p);
    assert_latido_detenido(&ruta).await;
}
