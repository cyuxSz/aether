//! Tests de integración del runner de procesos.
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

/// Directorio temporal no adivinable; se borra al soltar el `TempDir`.
fn dir_temporal() -> tempfile::TempDir {
    tempfile::tempdir().expect("directorio temporal")
}

fn ruta_latido(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("latido")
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

/// Espera a que el archivo de conteo tenga al menos `min` bytes.
async fn esperar_latido_vivo_con(ruta: &Path, min: u64) {
    let inicio = Instant::now();
    while tam(ruta) < min {
        assert!(
            inicio.elapsed() < Duration::from_secs(15),
            "el hijo nunca empezó a escribir"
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

// programa, args, cwd y entorno.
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
    let tmp = dir_temporal();
    let dir = tmp.path().to_path_buf();
    let mut p = lanzar(spec(&["cwd"]).cwd(&dir)).expect("lanzar");
    let v = siguiente_json(&mut p).await;
    let cwd = PathBuf::from(v["cwd"].as_str().expect("cwd"));
    assert_eq!(
        cwd.canonicalize().expect("canonicalizar cwd"),
        dir.canonicalize().expect("canonicalizar temp")
    );
    con_limite(p.esperar()).await.expect("esperar");
}

// NDJSON ida y vuelta.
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

// un lanzador `.cmd` (como los que instala npm) sigue con stdin/stdout en pipe.
#[cfg(windows)]
#[tokio::test]
async fn lanzador_cmd_conserva_stdin_y_stdout() {
    let dir = dir_temporal();
    let lanzador = dir.path().join("agente.cmd");
    std::fs::write(&lanzador, format!("@\"{ECO}\" eco\r\n")).expect("escribir .cmd");
    let mut p = lanzar(Spec::new(&lanzador)).expect("lanzar");
    p.escribir_json(&json!({"hola": 1}))
        .await
        .expect("escribir");
    assert_eq!(siguiente_json(&mut p).await, json!({"hola": 1}));
    p.cerrar_stdin().await.expect("cerrar stdin");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert!(t.exito(), "{t:?}");
}

// líneas no JSON se conservan, en orden.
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

// stderr en buffer circular acotado.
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

// código de salida y evento de terminación.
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
    let t = (*con_limite(rx.wait_for(Option::is_some))
        .await
        .expect("canal de terminación"))
    .expect("terminación");
    assert_eq!(t.codigo, Some(3));
    assert!(!t.forzada);
}

// cancelación amable.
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

// cancelación forzada tras el plazo.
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

// cancelar mata el árbol (hijo terco).
#[tokio::test]
async fn cancelar_mata_al_nieto_con_hijo_terco() {
    let dir = dir_temporal();
    let ruta = ruta_latido(&dir);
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

// cancelar mata el árbol aunque el hijo salga amable.
#[tokio::test]
async fn cancelar_mata_al_nieto_con_hijo_amable() {
    let dir = dir_temporal();
    let ruta = ruta_latido(&dir);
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

// soltar el Proceso mata el árbol.
#[tokio::test]
async fn soltar_proceso_mata_el_arbol() {
    let dir = dir_temporal();
    let ruta = ruta_latido(&dir);
    let ruta_s = ruta.to_string_lossy().into_owned();
    let mut p = lanzar(spec(&["nieto", &ruta_s, "terco"])).expect("lanzar");
    let _ = siguiente_json(&mut p).await;
    esperar_latido_vivo(&ruta).await;
    drop(p);
    assert_latido_detenido(&ruta).await;
}

// El programa se resuelve contra PATH, nunca contra el cwd.
#[tokio::test]
async fn programa_en_cwd_no_se_ejecuta() {
    const NOMBRE: &str = "aether_falso_prog";
    let en_path = dir_temporal();
    let cwd = dir_temporal();
    std::fs::copy(
        ECO,
        en_path
            .path()
            .join(format!("{NOMBRE}{}", std::env::consts::EXE_SUFFIX)),
    )
    .expect("copiar eco al PATH");
    let marca = cwd.path().join("plantado.txt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let f = cwd.path().join(NOMBRE);
        std::fs::write(
            &f,
            "#!/bin/sh
touch plantado.txt
",
        )
        .expect("plantar");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    #[cfg(windows)]
    {
        std::fs::write(
            cwd.path().join(format!("{NOMBRE}.bat")),
            "@echo off
echo x> plantado.txt
",
        )
        .expect("plantar");
        std::fs::write(
            cwd.path().join(format!("{NOMBRE}.cmd")),
            "@echo off
echo x> plantado.txt
",
        )
        .expect("plantar");
    }
    let mut p = lanzar(
        Spec::new(NOMBRE)
            .args(["salir", "5"])
            .cwd(cwd.path())
            .env("PATH", en_path.path())
            .env("PATHEXT", ".EXE;.BAT;.CMD"),
    )
    .expect("lanzar");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert_eq!(t.codigo, Some(5), "debió correr el del PATH");
    assert!(!marca.exists(), "se ejecutó el programa plantado en el cwd");
}

#[tokio::test]
async fn programa_solo_en_cwd_no_se_encuentra() {
    let cwd = dir_temporal();
    std::fs::copy(
        ECO,
        cwd.path()
            .join(format!("aether_solo_cwd{}", std::env::consts::EXE_SUFFIX)),
    )
    .expect("copiar");
    let vacio = dir_temporal();
    let r = lanzar(
        Spec::new("aether_solo_cwd")
            .cwd(cwd.path())
            .env("PATH", vacio.path()),
    );
    let e = r.err().expect("debe fallar");
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    assert!(e.to_string().contains("aether_solo_cwd"));
}

#[tokio::test]
async fn ruta_relativa_con_separador_se_rechaza() {
    let e = lanzar(Spec::new("./eco_prueba").arg("salir"))
        .err()
        .expect("debe fallar");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
}

// Al cosechar al hijo se mata a los residuales del grupo, sin
// esperar a cancelar ni a soltar el Proceso.
#[cfg(unix)]
#[tokio::test]
async fn residuales_mueren_al_cosechar_al_hijo() {
    let dir = dir_temporal();
    let ruta = ruta_latido(&dir);
    let ruta_s = ruta.to_string_lossy().into_owned();
    let mut p = lanzar(spec(&["huerfano", &ruta_s])).expect("lanzar");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert_eq!(t.codigo, Some(0));
    // `p` sigue vivo: el kill vino de la tarea de espera.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let a = tam(&ruta);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        a,
        tam(&ruta),
        "el residual sigue vivo tras cosechar al hijo"
    );
    drop(p);
}

#[tokio::test]
async fn linea_mas_larga_que_el_tope_se_descarta_y_la_lectura_continua() {
    let mut p = lanzar(spec(&["larga", "100000"]).max_bytes_linea(1024)).expect("lanzar");
    assert_eq!(siguiente_json(&mut p).await, json!({"a": 1}));
    match con_limite(p.siguiente_linea()).await {
        Some(Linea::Truncada { bytes }) => assert_eq!(bytes, 100_001),
        otra => panic!("se esperaba línea truncada, llegó {otra:?}"),
    }
    assert_eq!(siguiente_json(&mut p).await, json!({"b": 2}));
    assert!(con_limite(p.siguiente_linea()).await.is_none());
    con_limite(p.esperar()).await.expect("esperar");
}

#[tokio::test]
async fn linea_dentro_del_tope_no_se_trunca() {
    let mut p = lanzar(spec(&["larga", "500"]).max_bytes_linea(1024)).expect("lanzar");
    assert_eq!(siguiente_json(&mut p).await, json!({"a": 1}));
    match con_limite(p.siguiente_linea()).await {
        Some(Linea::Cruda(s)) => assert_eq!(s.len(), 500),
        otra => panic!("se esperaba línea cruda, llegó {otra:?}"),
    }
    assert_eq!(siguiente_json(&mut p).await, json!({"b": 2}));
    con_limite(p.esperar()).await.expect("esperar");
}

#[tokio::test]
async fn capacidad_cero_se_rechaza() {
    let e = lanzar(spec(&["mixto"]).capacidad_lineas(0))
        .err()
        .expect("debe fallar");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
}

// Sin consumidor, el canal acotado frena al lector y el hijo se bloquea al
// escribir; cancelar sigue terminando.
#[tokio::test]
async fn rafaga_sin_consumidor_bloquea_al_hijo_y_cancelar_termina() {
    let dir = dir_temporal();
    let ruta = ruta_latido(&dir);
    let ruta_s = ruta.to_string_lossy().into_owned();
    let cap = 16;
    let mut p = lanzar(
        spec(&["rafaga", &ruta_s])
            .capacidad_lineas(cap)
            .plazo_amable(Duration::from_millis(200)),
    )
    .expect("lanzar");
    esperar_latido_vivo(&ruta).await;
    // El conteo se estabiliza: el hijo quedó bloqueado en su escritura.
    let mut previo = tam(&ruta);
    let inicio = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let ahora = tam(&ruta);
        if ahora == previo {
            break;
        }
        previo = ahora;
        assert!(
            inicio.elapsed() < Duration::from_secs(20),
            "el hijo nunca se bloqueó"
        );
    }
    // Cota: cola + línea en vuelo + BufReader (8 KiB) + pipe del SO (hasta
    // 1 MiB en algunos sistemas), a 100 bytes por línea.
    let max = cap as u64 + 2 + (8 * 1024 + 1024 * 1024) / 100;
    assert!(previo <= max, "líneas escritas = {previo}, máximo {max}");
    let t = con_limite(p.cancelar()).await.expect("cancelar");
    assert!(t.forzada, "el hijo bloqueado no sale solo: {t:?}");
    // Solo quedan las líneas encoladas, no una cantidad ilimitada.
    let mut leidas = 0;
    while con_limite(p.siguiente_linea()).await.is_some() {
        leidas += 1;
    }
    assert!(leidas <= cap, "se leyeron {leidas} líneas, cap {cap}");
}

// El presupuesto de bytes frena al lector aunque el canal tenga hueco de sobra.
#[tokio::test]
async fn lineas_grandes_sin_consumidor_respetan_el_presupuesto_de_bytes() {
    let dir = dir_temporal();
    let ruta = ruta_latido(&dir);
    let ruta_s = ruta.to_string_lossy().into_owned();
    let mib = 1024 * 1024;
    let mut p = lanzar(
        spec(&["grande", &mib.to_string(), &ruta_s])
            .max_bytes_linea(2 * mib)
            .max_bytes_en_vuelo(4 * mib)
            .plazo_amable(Duration::from_millis(200)),
    )
    .expect("lanzar");
    esperar_latido_vivo_con(&ruta, 1).await;
    let mut previo = tam(&ruta);
    let inicio = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let ahora = tam(&ruta);
        if ahora == previo {
            break;
        }
        previo = ahora;
        assert!(
            inicio.elapsed() < Duration::from_secs(20),
            "el hijo nunca se bloqueó"
        );
    }
    // Presupuesto (4 MiB) + línea retenida por el lector + línea en lectura
    // + pipe del SO; muy por debajo de lo que cabría sin presupuesto.
    assert!(previo <= 8, "líneas escritas = {previo}, máximo 8");
    let t = con_limite(p.cancelar()).await.expect("cancelar");
    assert!(t.forzada, "el hijo bloqueado no sale solo: {t:?}");
    let mut leidas = 0;
    while con_limite(p.siguiente_linea()).await.is_some() {
        leidas += 1;
    }
    assert!(leidas <= 4, "se leyeron {leidas} líneas, máximo 4");
}

#[tokio::test]
async fn presupuesto_de_bytes_cero_se_rechaza() {
    let e = lanzar(spec(&["mixto"]).max_bytes_en_vuelo(0))
        .err()
        .expect("debe fallar");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
}

// Aunque nadie lea, esperar no deja al hijo bloqueado escribiendo.
#[tokio::test]
async fn esperar_sin_consumidor_no_cuelga_con_muchas_lineas() {
    let cap = 16;
    let mut p = lanzar(spec(&["muchas", "20000"]).capacidad_lineas(cap)).expect("lanzar");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert!(t.exito(), "{t:?}");
    let mut leidas = 0;
    while con_limite(p.siguiente_linea()).await.is_some() {
        leidas += 1;
    }
    assert!(leidas <= 2 * cap, "se conservaron {leidas} líneas");
    assert!(leidas > 0, "debían conservarse algunas líneas");
}

// medición de memoria del hijo.
#[tokio::test]
async fn memoria_de_proceso_vivo_y_none_al_terminar() {
    let mut p = lanzar(spec(&["amable"])).expect("lanzar");
    let m = p.memoria();
    #[cfg(windows)]
    {
        let m = m.expect("memoria del hijo vivo");
        assert!(m.working_set_bytes > 0, "{m:?}");
        assert!(m.privada_bytes > 0, "{m:?}");
    }
    #[cfg(not(windows))]
    assert!(m.is_none(), "{m:?}");

    con_limite(p.cerrar_stdin()).await.expect("cerrar stdin");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert!(t.exito(), "{t:?}");
    assert!(p.memoria().is_none());
}

#[cfg(windows)]
#[tokio::test]
async fn memoria_refleja_reserva_privada_en_windows() {
    let mut p = lanzar(spec(&["reservar", "32"])).expect("lanzar");
    assert_eq!(siguiente_json(&mut p).await, json!({"listo": true}));
    let m = p.memoria().expect("memoria del hijo vivo");
    assert!(
        m.privada_bytes >= 30 * 1024 * 1024,
        "la reserva no se refleja: {m:?}"
    );
    con_limite(p.cerrar_stdin()).await.expect("cerrar stdin");
    let t = con_limite(p.esperar()).await.expect("esperar");
    assert!(t.exito(), "{t:?}");
    assert!(p.memoria().is_none());
}
