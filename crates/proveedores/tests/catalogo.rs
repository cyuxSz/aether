//! Tests del catálogo declarativo de agentes y de la autodetección de CLIs.
//!
//! La detección se prueba con un `PATH` falso en directorios temporales donde
//! se copia el binario auxiliar `version_prueba` (`src/bin/version_prueba.rs`)
//! con el nombre de cada ejecutable.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_proveedores::catalogo::{
    AgenteDetectado, Catalogo, EntornoBusqueda, ErrorCatalogo, MAX_BYTES_ARCHIVO_CATALOGO,
    Protocolo, detectar, detectar_con_version, parsear_version,
};
use aether_proveedores::{Capacidades, acp, claude};
use serde_json::{Value, json};

const BIN_VERSION: &str = env!("CARGO_BIN_EXE_version_prueba");
const EXE: &str = std::env::consts::EXE_SUFFIX;

// ---------------------------------------------------------------------------
// Utilidades
// ---------------------------------------------------------------------------

fn capacidades_json() -> Value {
    json!({
        "aprobaciones": true,
        "streaming_parcial": true,
        "interrupcion_turno": true,
        "steering": false,
        "follow_up": true,
        "reanudar_sesion": false
    })
}

fn manifiesto(id: &str, ejecutable: &str) -> Value {
    json!({
        "id": id,
        "nombre": format!("Agente {id}"),
        "ejecutables": [ejecutable],
        "protocolo": "acp",
        "argumentos": ["acp"],
        "argumentos_version": ["--version"],
        "capacidades": capacidades_json()
    })
}

fn catalogo_de(agentes: Vec<Value>) -> Catalogo {
    let texto = json!({ "agentes": agentes }).to_string();
    Catalogo::desde_json(&texto).expect("catálogo de prueba válido")
}

fn rechaza(agente: Value) -> ErrorCatalogo {
    let texto = json!({ "agentes": [agente] }).to_string();
    Catalogo::desde_json(&texto).expect_err("el manifiesto debía rechazarse")
}

fn integrado() -> Catalogo {
    Catalogo::integrado().expect("catálogo integrado válido")
}

/// Copia el binario auxiliar a `dir/<nombre><EXE_SUFFIX>` con permiso de ejecución.
fn instalar(dir: &Path, nombre: &str) -> PathBuf {
    let destino = dir.join(format!("{nombre}{EXE}"));
    std::fs::copy(BIN_VERSION, &destino).expect("copiar binario auxiliar");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permisos = std::fs::metadata(&destino).unwrap().permissions();
        permisos.set_mode(0o755);
        std::fs::set_permissions(&destino, permisos).unwrap();
    }
    destino
}

fn extensiones_defecto() -> Vec<String> {
    if cfg!(windows) {
        vec![".EXE".to_owned()]
    } else {
        Vec::new()
    }
}

fn entorno(path: Vec<PathBuf>) -> EntornoBusqueda {
    EntornoBusqueda {
        path,
        extensiones: extensiones_defecto(),
        bases: Vec::new(),
    }
}

fn ids(detectados: &[AgenteDetectado]) -> Vec<&str> {
    detectados.iter().map(|d| d.id.as_str()).collect()
}

fn mismo_archivo(a: &Path, b: &Path) -> bool {
    std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
}

// ---------------------------------------------------------------------------
// Catálogo integrado
// ---------------------------------------------------------------------------

#[test]
fn integrado_contiene_los_agentes_soportados_con_ids_unicos() {
    let cat = integrado();
    let ids: Vec<&str> = cat.agentes().iter().map(|m| m.id.as_str()).collect();
    for esperado in ["claude", "codex", "opencode", "antigravity", "gemini"] {
        assert!(ids.contains(&esperado), "falta {esperado} en {ids:?}");
    }
    let mut unicos = ids.clone();
    unicos.sort_unstable();
    unicos.dedup();
    assert_eq!(unicos.len(), ids.len(), "ids duplicados: {ids:?}");
    for m in cat.agentes() {
        assert!(!m.nombre.trim().is_empty(), "{} sin nombre visible", m.id);
        assert!(!m.ejecutables.is_empty(), "{} sin ejecutables", m.id);
    }
}

#[test]
fn integrado_claude_usa_stream_json_y_reanuda_con_resume() {
    let cat = integrado();
    let m = cat.obtener("claude").expect("claude");
    assert_eq!(m.protocolo, Protocolo::StreamJson);
    assert!(m.ejecutables.iter().any(|e| e == "claude"));
    assert_eq!(
        m.argumentos_version.as_deref(),
        Some(&["--version".to_owned()][..])
    );
    let reanudar = m
        .argumentos_reanudacion("abc-123_x")
        .expect("claude admite reanudar");
    assert_eq!(
        reanudar,
        vec!["--resume".to_owned(), "abc-123_x".to_owned()]
    );
    assert_eq!(Capacidades::from(m.capacidades), claude::capacidades());
}

#[test]
fn integrado_opencode_y_antigravity_usan_acp() {
    let cat = integrado();

    let opencode = cat.obtener("opencode").expect("opencode");
    assert_eq!(opencode.protocolo, Protocolo::Acp);
    assert!(opencode.ejecutables.iter().any(|e| e == "opencode"));
    assert_eq!(opencode.argumentos, vec!["acp".to_owned()]);
    assert!(opencode.argumentos_version.is_some());
    assert_eq!(Capacidades::from(opencode.capacidades), acp::capacidades());

    let agy = cat.obtener("antigravity").expect("antigravity");
    assert_eq!(agy.protocolo, Protocolo::Acp);
    assert!(agy.ejecutables.iter().any(|e| e == "agy"));
    assert_eq!(agy.argumentos, vec!["acp".to_owned()]);
    // `agy` no tiene un flag de versión: no se consulta.
    assert!(agy.argumentos_version.is_none());
    assert!(
        agy.ubicaciones
            .iter()
            .any(|u| u.base == "LOCALAPPDATA" && u.ruta == ["agy", "bin"]),
        "falta la ubicación conocida de agy"
    );
    assert_eq!(Capacidades::from(agy.capacidades), acp::capacidades());
}

#[test]
fn integrado_gemini_y_codex_usan_acp() {
    let cat = integrado();
    for id in ["gemini", "codex"] {
        let m = cat.obtener(id).expect(id);
        assert_eq!(m.protocolo, Protocolo::Acp, "{id}");
    }
    assert!(
        cat.obtener("gemini")
            .unwrap()
            .ejecutables
            .iter()
            .any(|e| e == "gemini")
    );
}

#[test]
fn obtener_id_desconocido_devuelve_none() {
    assert!(integrado().obtener("no-existe").is_none());
}

#[test]
fn reanudacion_sin_soporte_o_con_id_peligroso_falla() {
    let cat = integrado();
    let opencode = cat.obtener("opencode").unwrap();
    assert!(opencode.argumentos_reanudacion("abc").is_err());

    let claude = cat.obtener("claude").unwrap();
    for id in ["", "a b", "a;b", "a&b", "$(x)", "-x", "a\nb", "../x"] {
        assert!(
            claude.argumentos_reanudacion(id).is_err(),
            "debía rechazar id de sesión {id:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Validación estricta
// ---------------------------------------------------------------------------

#[test]
fn desde_json_acepta_manifiesto_minimo() {
    let cat = catalogo_de(vec![manifiesto("mio", "mio")]);
    let m = cat.obtener("mio").unwrap();
    assert_eq!(m.ejecutables, vec!["mio".to_owned()]);
    assert!(m.argumentos_reanudar.is_none());
    assert!(m.ubicaciones.is_empty());
}

#[test]
fn rechaza_json_invalido_y_campos_desconocidos() {
    assert!(Catalogo::desde_json("{no es json").is_err());
    let mut m = manifiesto("mio", "mio");
    m["campo_extra"] = json!(1);
    rechaza(m);
    let texto = json!({ "agentes": [], "otro": 1 }).to_string();
    assert!(Catalogo::desde_json(&texto).is_err());
}

#[test]
fn rechaza_ids_invalidos_o_duplicados() {
    for id in ["", "Claude", "a b", "a/b", "a.b", "-a"] {
        rechaza(manifiesto(id, "mio"));
    }
    let texto = json!({ "agentes": [manifiesto("mio", "a"), manifiesto("mio", "b")] }).to_string();
    let err = Catalogo::desde_json(&texto).expect_err("id duplicado");
    assert!(matches!(err, ErrorCatalogo::Invalido(_)), "{err:?}");
}

#[test]
fn rechaza_nombre_visible_vacio_o_con_control() {
    for nombre in ["", "   ", "a\nb", "a\u{7}b"] {
        let mut m = manifiesto("mio", "mio");
        m["nombre"] = json!(nombre);
        rechaza(m);
    }
}

#[test]
fn rechaza_ejecutables_con_rutas_o_nombres_sospechosos() {
    let mut vacio = manifiesto("mio", "mio");
    vacio["ejecutables"] = json!([]);
    rechaza(vacio);

    for ejecutable in [
        "",
        "../mio",
        "..",
        ".mio",
        "-mio",
        "dir/mio",
        "dir\\mio",
        "/usr/bin/mio",
        "C:\\mio.exe",
        "C:mio",
        "mio exe",
        "mio;rm",
        "mio&x",
        "mio|x",
        "mio\0",
    ] {
        let err = rechaza(manifiesto("mio", ejecutable));
        assert!(matches!(err, ErrorCatalogo::Invalido(_)), "{ejecutable:?}");
    }
}

#[test]
fn rechaza_argumentos_con_metacaracteres_de_shell() {
    for arg in [
        "a&b", "a|b", "a;b", "a>b", "a<b", "$(x)", "`x`", "%PATH%", "a^b", "a!b", "a b", "a\"b",
        "a'b", "a\nb", "a*", "a?", "", "{sesion}",
    ] {
        let mut m = manifiesto("mio", "mio");
        m["argumentos"] = json!([arg]);
        rechaza(m);

        let mut m = manifiesto("mio", "mio");
        m["argumentos_version"] = json!([arg]);
        rechaza(m);
    }
}

#[test]
fn reanudar_exige_el_marcador_de_sesion_como_argumento_completo() {
    let mut ok = manifiesto("mio", "mio");
    ok["argumentos_reanudar"] = json!(["--resume", "{sesion}"]);
    let cat = catalogo_de(vec![ok]);
    assert_eq!(
        cat.obtener("mio")
            .unwrap()
            .argumentos_reanudacion("s1")
            .unwrap(),
        vec!["--resume".to_owned(), "s1".to_owned()]
    );

    for args in [
        json!(["--resume"]),
        json!(["--resume={sesion}"]),
        json!(["{sesion}", "{sesion}"]),
        json!(["--resume", "{otra}"]),
        json!(["--resume", "a;b", "{sesion}"]),
    ] {
        let mut m = manifiesto("mio", "mio");
        m["argumentos_reanudar"] = args;
        rechaza(m);
    }
}

#[test]
fn rechaza_ubicaciones_con_base_no_permitida_o_segmentos_sospechosos() {
    let mut ok = manifiesto("mio", "mio");
    ok["ubicaciones"] = json!([{ "base": "LOCALAPPDATA", "ruta": ["mio", "bin"] }]);
    catalogo_de(vec![ok]);

    for ubicacion in [
        json!({ "base": "TEMP", "ruta": ["mio"] }),
        json!({ "base": "PATH", "ruta": ["mio"] }),
        json!({ "base": "", "ruta": ["mio"] }),
        json!({ "base": "LOCALAPPDATA", "ruta": [".."] }),
        json!({ "base": "LOCALAPPDATA", "ruta": ["."] }),
        json!({ "base": "LOCALAPPDATA", "ruta": ["a/b"] }),
        json!({ "base": "LOCALAPPDATA", "ruta": ["a\\b"] }),
        json!({ "base": "LOCALAPPDATA", "ruta": ["C:"] }),
        json!({ "base": "LOCALAPPDATA", "ruta": [""] }),
        json!({ "base": "LOCALAPPDATA", "ruta": ["%TEMP%"] }),
    ] {
        let mut m = manifiesto("mio", "mio");
        m["ubicaciones"] = json!([ubicacion]);
        rechaza(m);
    }
}

#[test]
fn rechaza_protocolo_desconocido() {
    let mut m = manifiesto("mio", "mio");
    m["protocolo"] = json!("shell");
    rechaza(m);
}

// ---------------------------------------------------------------------------
// Sobrescritura por archivo del usuario
// ---------------------------------------------------------------------------

#[test]
fn sobrescritura_reemplaza_por_id_y_anade_nuevos() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("agentes.json");
    let mut claude = manifiesto("claude", "claude-propio");
    claude["nombre"] = json!("Claude propio");
    claude["protocolo"] = json!("stream-json");
    std::fs::write(
        &ruta,
        json!({ "agentes": [claude, manifiesto("nuevo", "nuevo")] }).to_string(),
    )
    .unwrap();

    let base = integrado();
    let total_base = base.agentes().len();
    let cat = base.con_sobrescritura(&ruta).expect("sobrescritura válida");

    assert_eq!(cat.agentes().len(), total_base + 1);
    let c = cat.obtener("claude").unwrap();
    assert_eq!(c.nombre, "Claude propio");
    assert_eq!(c.ejecutables, vec!["claude-propio".to_owned()]);
    assert!(cat.obtener("opencode").is_some());
    assert_eq!(cat.agentes().last().unwrap().id, "nuevo");
}

#[test]
fn sobrescritura_rechaza_ruta_relativa_inexistente_grande_o_invalida() {
    let base = integrado();
    let err = base
        .clone()
        .con_sobrescritura(Path::new("agentes.json"))
        .expect_err("ruta relativa");
    assert!(matches!(err, ErrorCatalogo::Invalido(_)), "{err:?}");

    let dir = tempfile::tempdir().unwrap();
    let err = base
        .clone()
        .con_sobrescritura(&dir.path().join("no-existe.json"))
        .expect_err("inexistente");
    assert!(matches!(err, ErrorCatalogo::Io(_)), "{err:?}");

    let grande = dir.path().join("grande.json");
    std::fs::write(&grande, vec![b' '; MAX_BYTES_ARCHIVO_CATALOGO + 1]).unwrap();
    assert!(base.clone().con_sobrescritura(&grande).is_err());

    let invalido = dir.path().join("invalido.json");
    std::fs::write(
        &invalido,
        json!({ "agentes": [manifiesto("ok", "ok"), manifiesto("malo", "../malo")] }).to_string(),
    )
    .unwrap();
    assert!(base.clone().con_sobrescritura(&invalido).is_err());
}

// ---------------------------------------------------------------------------
// Detección pasiva (sin ejecutar nada)
// ---------------------------------------------------------------------------

#[test]
fn path_vacio_no_detecta_nada() {
    assert!(detectar(&integrado(), &entorno(Vec::new())).is_empty());
}

#[test]
fn detecta_ejecutables_del_path_en_orden_del_catalogo_sin_version() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = instalar(dir.path(), "opencode");
    let claude = instalar(dir.path(), "claude");

    let detectados = detectar(&integrado(), &entorno(vec![dir.path().to_path_buf()]));
    let ids = ids(&detectados);
    assert!(
        ids.contains(&"claude") && ids.contains(&"opencode"),
        "{ids:?}"
    );
    assert_eq!(ids.len(), 2, "{ids:?}");
    let pos_claude = ids.iter().position(|i| *i == "claude").unwrap();
    let pos_opencode = ids.iter().position(|i| *i == "opencode").unwrap();
    let cat = integrado();
    let orden: Vec<&str> = cat.agentes().iter().map(|m| m.id.as_str()).collect();
    let orden_claude = orden.iter().position(|i| *i == "claude").unwrap();
    let orden_opencode = orden.iter().position(|i| *i == "opencode").unwrap();
    assert_eq!(pos_claude < pos_opencode, orden_claude < orden_opencode);

    for d in &detectados {
        assert!(d.version.is_none(), "sin opción explícita no hay versión");
        assert!(d.ruta.is_absolute());
        let esperado = if d.id == "claude" { &claude } else { &opencode };
        assert!(mismo_archivo(&d.ruta, esperado));
    }
}

#[test]
fn gana_el_primer_directorio_del_path() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    instalar(b.path(), "claude");
    let en_a = instalar(a.path(), "claude");

    let detectados = detectar(
        &integrado(),
        &entorno(vec![a.path().to_path_buf(), b.path().to_path_buf()]),
    );
    assert_eq!(ids(&detectados), vec!["claude"]);
    assert!(mismo_archivo(&detectados[0].ruta, &en_a));
}

#[test]
fn ignora_directorios_con_nombre_de_ejecutable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(format!("claude{EXE}"))).unwrap();
    std::fs::create_dir(dir.path().join("claude.cmd")).unwrap();
    let mut ent = entorno(vec![dir.path().to_path_buf()]);
    ent.extensiones.push(".CMD".to_owned());
    assert!(detectar(&integrado(), &ent).is_empty());
}

#[test]
fn ignora_entradas_relativas_del_path() {
    // El directorio de trabajo de los tests de integración es la raíz del crate.
    let dir = tempfile::Builder::new()
        .prefix(".deteccion-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    instalar(dir.path(), "claude");
    let relativo = PathBuf::from(dir.path().file_name().unwrap());
    assert!(relativo.is_relative());
    assert!(
        relativo.join(format!("claude{EXE}")).exists(),
        "el directorio relativo debía resolverse desde el cwd"
    );
    assert!(detectar(&integrado(), &entorno(vec![relativo, PathBuf::new()])).is_empty());
}

#[cfg(windows)]
#[test]
fn respeta_extensiones_y_no_distingue_mayusculas() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("claude.cmd"), "@echo off\r\n").unwrap();

    let solo_exe = entorno(vec![dir.path().to_path_buf()]);
    assert!(detectar(&integrado(), &solo_exe).is_empty());

    let mut con_cmd = entorno(vec![dir.path().to_path_buf()]);
    con_cmd.extensiones = vec![".exe".to_owned(), ".Cmd".to_owned()];
    let detectados = detectar(&integrado(), &con_cmd);
    assert_eq!(ids(&detectados), vec!["claude"]);
    assert!(mismo_archivo(
        &detectados[0].ruta,
        &dir.path().join("claude.cmd")
    ));
}

#[cfg(windows)]
#[test]
fn ignora_extensiones_ejecutables_fuera_de_la_lista_permitida() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("claude.ps1"), "").unwrap();
    std::fs::write(dir.path().join("claude.js"), "").unwrap();
    let mut ent = entorno(vec![dir.path().to_path_buf()]);
    ent.extensiones = vec![".PS1".to_owned(), ".JS".to_owned()];
    assert!(detectar(&integrado(), &ent).is_empty());
}

#[cfg(unix)]
#[test]
fn ignora_archivos_sin_permiso_de_ejecucion() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("claude");
    std::fs::write(&ruta, "#!/bin/sh\n").unwrap();
    let mut permisos = std::fs::metadata(&ruta).unwrap().permissions();
    permisos.set_mode(0o644);
    std::fs::set_permissions(&ruta, permisos).unwrap();
    assert!(detectar(&integrado(), &entorno(vec![dir.path().to_path_buf()])).is_empty());
}

#[test]
fn detecta_en_ubicaciones_conocidas_si_la_base_esta_definida() {
    let base = tempfile::tempdir().unwrap();
    let bin = base.path().join("agy").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agy = instalar(&bin, "agy");

    // Sin la base en el entorno no se busca ahí.
    assert!(detectar(&integrado(), &entorno(Vec::new())).is_empty());

    let mut ent = entorno(Vec::new());
    ent.bases = vec![("LOCALAPPDATA".to_owned(), base.path().to_path_buf())];
    let detectados = detectar(&integrado(), &ent);
    assert_eq!(ids(&detectados), vec!["antigravity"]);
    assert!(mismo_archivo(&detectados[0].ruta, &agy));
}

#[test]
fn el_path_tiene_prioridad_sobre_las_ubicaciones_conocidas() {
    let base = tempfile::tempdir().unwrap();
    let bin = base.path().join("agy").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    instalar(&bin, "agy");
    let path = tempfile::tempdir().unwrap();
    let en_path = instalar(path.path(), "agy");

    let mut ent = entorno(vec![path.path().to_path_buf()]);
    ent.bases = vec![("LOCALAPPDATA".to_owned(), base.path().to_path_buf())];
    let detectados = detectar(&integrado(), &ent);
    assert_eq!(ids(&detectados), vec!["antigravity"]);
    assert!(mismo_archivo(&detectados[0].ruta, &en_path));
}

#[test]
fn ignora_bases_relativas() {
    // El directorio de trabajo de los tests de integración es la raíz del crate.
    let dir = tempfile::Builder::new()
        .prefix(".bases-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    let bin = dir.path().join("agy").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    instalar(&bin, "agy");
    let relativa = PathBuf::from(dir.path().file_name().unwrap());
    assert!(relativa.is_relative());
    assert!(
        relativa
            .join("agy")
            .join("bin")
            .join(format!("agy{EXE}"))
            .exists(),
        "la base relativa debía resolverse desde el cwd"
    );
    let mut ent = entorno(Vec::new());
    ent.bases = vec![("LOCALAPPDATA".to_owned(), relativa)];
    assert!(detectar(&integrado(), &ent).is_empty());
}

#[test]
fn detectar_no_ejecuta_ningun_binario() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "marca");
    let cat = catalogo_de(vec![manifiesto("marca", "marca")]);

    let detectados = detectar(&cat, &entorno(vec![dir.path().to_path_buf()]));
    assert_eq!(ids(&detectados), vec!["marca"]);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !dir.path().join("ejecutado.txt").exists(),
        "la detección pasiva no debe ejecutar nada"
    );
}

#[test]
fn entorno_del_sistema_solo_conserva_rutas_absolutas() {
    let ent = EntornoBusqueda::del_sistema();
    assert!(ent.path.iter().all(|p| p.is_absolute()), "{:?}", ent.path);
    assert!(ent.bases.iter().all(|(_, p)| p.is_absolute()));
    if cfg!(windows) {
        let permitidas = [".exe", ".cmd", ".bat", ".com"];
        assert!(
            ent.extensiones
                .iter()
                .all(|e| permitidas.contains(&e.to_ascii_lowercase().as_str())),
            "{:?}",
            ent.extensiones
        );
    }
}

// ---------------------------------------------------------------------------
// Versión (solo con opción explícita)
// ---------------------------------------------------------------------------

#[test]
fn parsea_versiones_habituales() {
    assert_eq!(
        parsear_version("2.1.336 (Claude Code)").as_deref(),
        Some("2.1.336")
    );
    assert_eq!(parsear_version("opencode v2.4.4").as_deref(), Some("2.4.4"));
    assert_eq!(
        parsear_version("codex-cli 0.98.0\n").as_deref(),
        Some("0.98.0")
    );
    assert_eq!(
        parsear_version("herramienta 1.2.3-beta.1 extra").as_deref(),
        Some("1.2.3-beta.1")
    );
    assert_eq!(parsear_version("\n\n  0.40.1\n").as_deref(), Some("0.40.1"));
    assert_eq!(parsear_version("sin numero de version"), None);
    assert_eq!(parsear_version(""), None);
    assert_eq!(parsear_version("solo 7"), None);
    let largo = format!("1.{}", "2".repeat(500));
    assert!(parsear_version(&largo).is_none_or(|v| v.len() <= 64));
}

const PLAZO: Duration = Duration::from_secs(10);

#[tokio::test]
async fn con_version_ejecuta_el_flag_declarado_y_parsea() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "claude");
    let detectados = detectar_con_version(
        &integrado(),
        &entorno(vec![dir.path().to_path_buf()]),
        PLAZO,
    )
    .await;
    assert_eq!(ids(&detectados), vec!["claude"]);
    assert_eq!(detectados[0].version.as_deref(), Some("1.2.3"));
}

#[tokio::test]
async fn con_version_codigo_de_error_da_version_none() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "falla");
    let cat = catalogo_de(vec![manifiesto("falla", "falla")]);
    let detectados =
        detectar_con_version(&cat, &entorno(vec![dir.path().to_path_buf()]), PLAZO).await;
    assert_eq!(ids(&detectados), vec!["falla"]);
    assert_eq!(detectados[0].version, None);
}

#[tokio::test]
async fn con_version_salida_sin_version_da_none() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "basura");
    let cat = catalogo_de(vec![manifiesto("basura", "basura")]);
    let detectados =
        detectar_con_version(&cat, &entorno(vec![dir.path().to_path_buf()]), PLAZO).await;
    assert_eq!(ids(&detectados), vec!["basura"]);
    assert_eq!(detectados[0].version, None);
}

#[tokio::test]
async fn con_version_respeta_el_plazo() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "lento");
    let cat = catalogo_de(vec![manifiesto("lento", "lento")]);
    let inicio = Instant::now();
    let detectados = detectar_con_version(
        &cat,
        &entorno(vec![dir.path().to_path_buf()]),
        Duration::from_millis(300),
    )
    .await;
    assert!(
        inicio.elapsed() < Duration::from_secs(10),
        "tardó {:?}",
        inicio.elapsed()
    );
    assert_eq!(ids(&detectados), vec!["lento"]);
    assert_eq!(detectados[0].version, None);
}

#[tokio::test]
async fn con_version_no_ejecuta_si_el_manifiesto_no_declara_flag() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "marca");
    let mut m = manifiesto("marca", "marca");
    m["argumentos_version"] = Value::Null;
    let cat = catalogo_de(vec![m]);
    let detectados =
        detectar_con_version(&cat, &entorno(vec![dir.path().to_path_buf()]), PLAZO).await;
    assert_eq!(ids(&detectados), vec!["marca"]);
    assert_eq!(detectados[0].version, None);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!dir.path().join("ejecutado.txt").exists());
}

#[tokio::test]
async fn con_version_varios_agentes_cada_uno_con_su_resultado() {
    let dir = tempfile::tempdir().unwrap();
    instalar(dir.path(), "claude");
    instalar(dir.path(), "opencode");
    instalar(dir.path(), "agy");
    let detectados = detectar_con_version(
        &integrado(),
        &entorno(vec![dir.path().to_path_buf()]),
        PLAZO,
    )
    .await;
    let por_id = |id: &str| detectados.iter().find(|d| d.id == id).expect(id);
    assert_eq!(por_id("claude").version.as_deref(), Some("1.2.3"));
    assert_eq!(por_id("opencode").version.as_deref(), Some("1.2.3"));
    // agy no declara flag de versión.
    assert_eq!(por_id("antigravity").version, None);
}
