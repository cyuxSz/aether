//! Tests de protocolo y sesión para el adaptador de Claude Code.
//!
//! Los tests de punta a punta usan el binario auxiliar `claude_prueba`
//! (`src/bin/claude_prueba.rs`) junto con las capturas saneadas de `tests/fixtures/`.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_proveedores::claude::{
    BloqueAsistente, BloqueUsuario, ConfigClaude, DecisionAprobacion, DeltaBloque, DeltaStream,
    ErrorClaude, EventoClaude, MAX_APROBACIONES_PENDIENTES, MAX_COLA_SEGUIMIENTO, SesionClaude,
    capacidades, codificar_inicializacion, codificar_interrupcion, codificar_mensaje_usuario,
    codificar_respuesta_aprobacion, construir_spec, decodificar_str, decodificar_valor,
};
use aether_proveedores::{Capacidades, EstadoEnvio, ModoEnvio};
use serde_json::{Value, json};

const BIN_PRUEBA: &str = env!("CARGO_BIN_EXE_claude_prueba");

fn ruta_fixture(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(nombre)
}

fn leer_fixture(nombre: &str) -> String {
    std::fs::read_to_string(ruta_fixture(nombre)).expect("leer fixture")
}

fn config_prueba(modo: &str) -> ConfigClaude {
    let mut cfg = ConfigClaude {
        programa: OsString::from(BIN_PRUEBA),
        ..ConfigClaude::default()
    };
    cfg.env
        .push((OsString::from("AETHER_PRUEBA_MODO"), OsString::from(modo)));
    cfg
}

fn config_reproducir(fixture: &str) -> ConfigClaude {
    let mut cfg = config_prueba("reproducir");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta_fixture(fixture).into_os_string(),
    ));
    cfg
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .expect("tiempo agotado en test")
}

// Configuración, flags del CLI y aislamiento del proceso.

#[test]
fn argumentos_base_y_opcionales() {
    let base = ConfigClaude::default()
        .argumentos()
        .expect("argumentos base");
    assert_eq!(
        base,
        vec![
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "manual",
            "--permission-prompts",
            "host",
            "--permission-prompt-tool",
            "stdio",
            "--settings",
            "{\"permissions\":{\"ask\":[\"Write\",\"Edit\",\"NotebookEdit\",\"Bash\",\"PowerShell\"]}}",
        ]
    );

    let completo = ConfigClaude {
        modelo: Some("claude-haiku-5-5".to_string()),
        reanudar: Some("00000000-0000-4000-8000-000000000003".to_string()),
        incluir_mensajes_parciales: true,
        ..ConfigClaude::default()
    };
    let args = completo.argumentos().expect("argumentos completos");
    assert_eq!(
        args,
        vec![
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "manual",
            "--permission-prompts",
            "host",
            "--permission-prompt-tool",
            "stdio",
            "--settings",
            "{\"permissions\":{\"ask\":[\"Write\",\"Edit\",\"NotebookEdit\",\"Bash\",\"PowerShell\"]}}",
            "--model",
            "claude-haiku-5-5",
            "--resume",
            "00000000-0000-4000-8000-000000000003",
            "--include-partial-messages",
        ]
    );
}

/// Herramientas integradas que pueden modificar archivos o ejecutar comandos.
const HERRAMIENTAS_QUE_MODIFICAN: &[&str] =
    &["Write", "Edit", "NotebookEdit", "Bash", "PowerShell"];

#[test]
fn herramientas_que_modifican_siempre_piden_aprobacion_al_host() {
    let args = ConfigClaude::default().argumentos().expect("argumentos");
    // Modo documentado del CLI (el alias `default` ya no figura en `--help`).
    let modo = args
        .iter()
        .position(|a| a == "--permission-mode")
        .expect("modo");
    assert_eq!(args[modo + 1], "manual");
    // Reglas `ask` por flag: prevalecen sobre las `allow` de cualquier archivo
    // de configuración, así que estas herramientas siempre llegan al host.
    let pos = args
        .iter()
        .position(|a| a == "--settings")
        .expect("--settings");
    let ajustes: serde_json::Value = serde_json::from_str(&args[pos + 1]).expect("JSON válido");
    let ask: Vec<&str> = ajustes["permissions"]["ask"]
        .as_array()
        .expect("lista ask")
        .iter()
        .map(|v| v.as_str().expect("nombre"))
        .collect();
    for h in HERRAMIENTAS_QUE_MODIFICAN {
        assert!(ask.contains(h), "{h} debe pedir aprobación");
    }
    assert!(ajustes["permissions"].get("allow").is_none());
    assert!(ajustes["permissions"].get("defaultMode").is_none());
    for prohibido in ["bypassPermissions", "acceptEdits", "dontAsk", "auto"] {
        assert!(!args.iter().any(|a| a == prohibido), "{prohibido}");
    }
}

#[test]
fn configuracion_rechaza_entradas_peligrosas() {
    for modelo_malo in [
        "",
        "   ",
        "--dangerously-skip-permissions",
        "-m",
        "haiku & calc",
        "haiku\nmalo",
    ] {
        let cfg = ConfigClaude {
            modelo: Some(modelo_malo.to_string()),
            ..ConfigClaude::default()
        };
        assert!(
            matches!(cfg.argumentos(), Err(ErrorClaude::ConfiguracionInvalida(_))),
            "debió rechazar modelo={modelo_malo:?}"
        );
    }

    for sesion_mala in [
        "",
        "   ",
        "--permission-mode",
        "../otro",
        "id con espacios",
        "id;rm",
    ] {
        let cfg = ConfigClaude {
            reanudar: Some(sesion_mala.to_string()),
            ..ConfigClaude::default()
        };
        assert!(
            matches!(cfg.argumentos(), Err(ErrorClaude::ConfiguracionInvalida(_))),
            "debió rechazar reanudar={sesion_mala:?}"
        );
    }

    let sin_programa = ConfigClaude {
        programa: OsString::from(""),
        ..ConfigClaude::default()
    };
    assert!(matches!(
        construir_spec(&sin_programa),
        Err(ErrorClaude::ConfiguracionInvalida(_))
    ));

    let env_invalido = ConfigClaude {
        env: vec![(OsString::from("MAL=CLAVE"), OsString::from("1"))],
        ..ConfigClaude::default()
    };
    assert!(matches!(
        construir_spec(&env_invalido),
        Err(ErrorClaude::ConfiguracionInvalida(_))
    ));
}

#[tokio::test]
async fn construir_spec_no_hereda_entorno_completo_y_rechaza_ruta_relativa() {
    // CARGO_MANIFEST_DIR existe en el host durante los tests, pero queda fuera
    // de la lista blanca del runner salvo paso explícito.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());

    let mut cfg = config_prueba("eco_env");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_VARS"),
        OsString::from("CARGO_MANIFEST_DIR,AETHER_EXPLICITA"),
    ));
    cfg.env
        .push((OsString::from("AETHER_EXPLICITA"), OsString::from("ok")));

    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar sesión");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("decodificar")
        .expect("evento eco_env");
    match ev {
        EventoClaude::Desconocido(v) => {
            assert_eq!(v["type"], "prueba_env");
            assert!(
                v["vars"]["CARGO_MANIFEST_DIR"].is_null(),
                "no debe heredarse entorno fuera de la lista blanca: {v}"
            );
            assert_eq!(v["vars"]["AETHER_EXPLICITA"], "ok");
        }
        otro => panic!("se esperaba Desconocido(prueba_env), llegó {otro:?}"),
    }
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");

    // Ruta relativa con separador rechazada al lanzar.
    let relativa = ConfigClaude {
        programa: OsString::from("./claude_prueba"),
        ..ConfigClaude::default()
    };
    assert!(SesionClaude::iniciar(relativa).await.is_err());
}

#[tokio::test]
async fn e2e_argumentos_llegan_al_proceso() {
    let dir = tempfile::tempdir().expect("directorio temporal");
    let mut cfg = config_prueba("eco_args");
    cfg.cwd = Some(dir.path().to_path_buf());
    cfg.modelo = Some("haiku".to_string());
    cfg.reanudar = Some("sess-123".to_string());
    cfg.incluir_mensajes_parciales = true;

    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("debe llegar prueba_args");
    match ev {
        EventoClaude::Desconocido(v) => {
            assert_eq!(v["type"], "prueba_args");
            let cwd_hijo = PathBuf::from(v["cwd"].as_str().expect("cwd"));
            assert_eq!(
                cwd_hijo.canonicalize().expect("canonicalizar cwd hijo"),
                dir.path().canonicalize().expect("canonicalizar tempdir")
            );
            assert_eq!(
                v["args"],
                json!([
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--permission-mode",
                    "manual",
                    "--permission-prompts",
                    "host",
                    "--permission-prompt-tool",
                    "stdio",
                    "--settings",
                    "{\"permissions\":{\"ask\":[\"Write\",\"Edit\",\"NotebookEdit\",\"Bash\",\"PowerShell\"]}}",
                    "--model",
                    "haiku",
                    "--resume",
                    "sess-123",
                    "--include-partial-messages",
                ])
            );
        }
        otro => panic!("se esperaba prueba_args, llegó {otro:?}"),
    }
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");
}

// Codificación de mensajes del host hacia stdin.

#[test]
fn codificar_mensajes_de_control_y_usuario() {
    assert_eq!(
        codificar_inicializacion("init-1").expect("init"),
        json!({
            "type": "control_request",
            "request_id": "init-1",
            "request": {"subtype": "initialize"}
        })
    );
    assert!(matches!(
        codificar_inicializacion("   "),
        Err(ErrorClaude::EntradaInvalida(_))
    ));

    assert_eq!(
        codificar_mensaje_usuario("hola mundo").expect("usuario"),
        json!({
            "type": "user",
            "message": {"role": "user", "content": "hola mundo"}
        })
    );
    assert!(matches!(
        codificar_mensaje_usuario("  \n\t "),
        Err(ErrorClaude::EntradaInvalida(_))
    ));

    let original = json!({"file_path": "C:\\repo\\a.txt", "content": "hola"});
    let allow_orig = codificar_respuesta_aprobacion(
        "req-1",
        &DecisionAprobacion::Permitir {
            entrada_actualizada: None,
        },
        Some(&original),
    )
    .expect("allow con entrada original");
    assert_eq!(
        allow_orig,
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "req-1",
                "response": {
                    "behavior": "allow",
                    "updatedInput": original
                }
            }
        })
    );

    let modificada = json!({"file_path": "C:\\repo\\b.txt", "content": "editado"});
    let allow_mod = codificar_respuesta_aprobacion(
        "req-1",
        &DecisionAprobacion::Permitir {
            entrada_actualizada: Some(modificada.clone()),
        },
        Some(&original),
    )
    .expect("allow con entrada actualizada");
    assert_eq!(
        allow_mod["response"]["response"]["updatedInput"],
        modificada
    );

    assert!(matches!(
        codificar_respuesta_aprobacion(
            "req-1",
            &DecisionAprobacion::Permitir {
                entrada_actualizada: None,
            },
            None,
        ),
        Err(ErrorClaude::EntradaInvalida(_))
    ));

    let deny = codificar_respuesta_aprobacion(
        "req-2",
        &DecisionAprobacion::Denegar {
            mensaje: "El usuario rechazó la acción.".to_string(),
        },
        None,
    )
    .expect("deny");
    assert_eq!(
        deny,
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "req-2",
                "response": {
                    "behavior": "deny",
                    "message": "El usuario rechazó la acción."
                }
            }
        })
    );
    assert!(matches!(
        codificar_respuesta_aprobacion(
            "req-2",
            &DecisionAprobacion::Denegar {
                mensaje: "  ".to_string(),
            },
            None,
        ),
        Err(ErrorClaude::EntradaInvalida(_))
    ));

    assert_eq!(
        codificar_interrupcion("int-1").expect("interrupt"),
        json!({
            "type": "control_request",
            "request_id": "int-1",
            "request": {"subtype": "interrupt"}
        })
    );
    assert!(matches!(
        codificar_interrupcion(""),
        Err(ErrorClaude::EntradaInvalida(_))
    ));
}

// Decodificación tolerante ante campos o tipos desconocidos y fallo cerrado en errores.

#[test]
fn decodificar_eventos_y_campos_desconocidos_no_rompen() {
    let futuro = json!({"type": "evento_nuevo_v9", "payload": {"x": 1}});
    assert_eq!(
        decodificar_valor(futuro.clone()).expect("desconocido"),
        EventoClaude::Desconocido(futuro)
    );

    let subtipo_sistema = json!({"type": "system", "subtype": "algo_futuro", "valor": 3});
    assert_eq!(
        decodificar_valor(subtipo_sistema.clone()).expect("system futuro"),
        EventoClaude::Desconocido(subtipo_sistema)
    );

    let subtipo_control = json!({
        "type": "control_request",
        "request_id": "req-x",
        "request": {"subtype": "futuro_control"}
    });
    assert_eq!(
        decodificar_valor(subtipo_control.clone()).expect("control futuro"),
        EventoClaude::Desconocido(subtipo_control)
    );

    // Valor JSON no objeto tampoco rompe.
    assert_eq!(
        decodificar_valor(json!([1, 2])).expect("array"),
        EventoClaude::Desconocido(json!([1, 2]))
    );

    // Campos desconocidos dentro de un evento conocido se ignoran; bloques nuevos van a Desconocido.
    let asistente_extra = json!({
        "type": "assistant",
        "campo_futuro": true,
        "message": {
            "id": "msg_1",
            "model": "claude-haiku-5-5",
            "role": "assistant",
            "content": [
                {"type": "text", "text": "hola", "extra": 1},
                {"type": "bloque_futuro", "k": "v"}
            ]
        }
    });
    match decodificar_valor(asistente_extra).expect("asistente con extra") {
        EventoClaude::Asistente(m) => {
            assert_eq!(m.bloques.len(), 2);
            assert_eq!(
                m.bloques[0],
                BloqueAsistente::Texto {
                    texto: "hola".to_string()
                }
            );
            assert!(matches!(m.bloques[1], BloqueAsistente::Desconocido(_)));
        }
        otro => panic!("esperaba Asistente, llegó {otro:?}"),
    }

    // `can_use_tool` sin request_id válido debe fallar (fail-closed).
    let permiso_roto = json!({
        "type": "control_request",
        "request_id": "",
        "request": {"subtype": "can_use_tool", "tool_name": "Write", "input": {}}
    });
    assert!(matches!(
        decodificar_valor(permiso_roto),
        Err(ErrorClaude::Protocolo(_))
    ));

    // Sintaxis JSON inválida en `decodificar_str`.
    assert!(matches!(
        decodificar_str("{no es json"),
        Err(ErrorClaude::Json(_))
    ));
}

// Decodificación y saneamiento de las capturas reales del CLI.

#[test]
fn decodificar_fixture_simple() {
    let texto = leer_fixture("simple.ndjson");
    let eventos: Vec<EventoClaude> = texto
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| decodificar_str(l).expect("decodificar línea de simple.ndjson"))
        .collect();

    assert_eq!(eventos.len(), 14);
    assert!(matches!(eventos[0], EventoClaude::HookIniciado(_)));
    assert!(matches!(eventos[1], EventoClaude::HookRespondido(_)));
    match &eventos[2] {
        EventoClaude::SistemaInit(init) => {
            assert_eq!(init.session_id, "00000000-0000-4000-8000-000000000003");
            assert_eq!(init.cwd.as_deref(), Some("C:\\repo"));
            assert_eq!(init.modelo.as_deref(), Some("claude-haiku-5-5"));
            assert_eq!(init.permission_mode.as_deref(), Some("default"));
            assert_eq!(init.tools, vec!["Read", "Write", "Bash"]);
        }
        otro => panic!("esperaba SistemaInit, llegó {otro:?}"),
    }
    assert!(matches!(eventos[3], EventoClaude::SistemaEstado(_)));
    assert!(matches!(eventos[4], EventoClaude::LimiteTasa(_)));

    // Deltas parciales de texto: "list" + "o" = "listo".
    let mut acumulado = String::new();
    for ev in &eventos {
        if let EventoClaude::EventoStream(se) = ev
            && let DeltaStream::ContentBlockDelta {
                delta: DeltaBloque::Texto { texto },
                ..
            } = &se.evento
        {
            acumulado.push_str(texto);
        }
    }
    assert_eq!(acumulado, "listo");

    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::EventoStream(se) if matches!(se.evento, DeltaStream::MessageStart { .. })
    )));
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::EventoStream(se) if matches!(se.evento, DeltaStream::MessageStop)
    )));
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::Asistente(m)
            if m.bloques.iter().any(|b| matches!(b, BloqueAsistente::Texto { texto } if texto == "listo"))
    )));

    match eventos.last().expect("último evento") {
        EventoClaude::Resultado(r) => {
            assert_eq!(r.subtype, "success");
            assert!(!r.es_error);
            assert_eq!(r.resultado.as_deref(), Some("listo"));
            assert!(r.costo_total_usd.unwrap_or(0.0) > 0.0);
            let uso = r.uso.as_ref().expect("uso en result");
            assert_eq!(uso.input_tokens, 2);
            assert_eq!(uso.output_tokens, 4);
        }
        otro => panic!("esperaba Resultado, llegó {otro:?}"),
    }
}

#[test]
fn decodificar_fixture_permiso() {
    let texto = leer_fixture("permiso.ndjson");
    let eventos: Vec<EventoClaude> = texto
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| decodificar_str(l).expect("decodificar línea de permiso.ndjson"))
        .collect();

    assert_eq!(eventos.len(), 12);
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::TokensPensamiento(t) if t.estimated_tokens == 262 && t.estimated_tokens_delta == 212
    )));
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::Asistente(m)
            if m.bloques.iter().any(|b| matches!(b, BloqueAsistente::Pensamiento { firma: Some(f), .. } if f == "firma"))
    )));
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::Asistente(m)
            if m.bloques.iter().any(|b| matches!(b, BloqueAsistente::UsoHerramienta { nombre, .. } if nombre == "Write"))
    )));
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::PermisoDenegado(p) if p.tool_name == "Write"
    )));
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::Usuario(u)
            if u.bloques.iter().any(|b| matches!(
                b,
                BloqueUsuario::ResultadoHerramienta {
                    contenido,
                    es_error: true,
                    ..
                } if contenido.como_texto().is_some_and(|t| t.contains("C:\\repo\\b.txt"))
            ))
    )));

    match eventos.last().expect("resultado") {
        EventoClaude::Resultado(r) => {
            assert_eq!(r.permisos_denegados.len(), 1);
            assert_eq!(r.permisos_denegados[0].tool_name, "Write");
        }
        otro => panic!("esperaba Resultado, llegó {otro:?}"),
    }
}

#[test]
fn decodificar_fixtures_aprobacion_y_cancelar() {
    for nombre in ["aprobacion-allow.log", "aprobacion-deny.log"] {
        let texto = leer_fixture(nombre);
        let eventos: Vec<EventoClaude> = texto
            .lines()
            .filter_map(|l| l.strip_prefix(">> "))
            .map(|l| decodificar_str(l).expect("decodificar línea >>"))
            .collect();

        assert!(
            eventos.iter().any(|e| matches!(
                e,
                EventoClaude::RespuestaControl(c) if c.request_id == "init-1" && c.subtype == "success"
            )),
            "falta RespuestaControl(init-1) en {nombre}"
        );
        assert!(
            eventos.iter().any(|e| matches!(
                e,
                EventoClaude::SolicitudAprobacion(s) if s.tool_name == "Write" && !s.request_id.is_empty()
            )),
            "falta SolicitudAprobacion en {nombre}"
        );
        assert!(
            matches!(eventos.last(), Some(EventoClaude::Resultado(r)) if !r.es_error),
            "último evento debe ser Resultado exitoso en {nombre}"
        );
    }

    let cancelar = leer_fixture("cancelar.log");
    let eventos: Vec<EventoClaude> = cancelar
        .lines()
        .filter_map(|l| l.strip_prefix(">> "))
        .map(|l| decodificar_str(l).expect("decodificar cancelar.log"))
        .collect();

    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::RespuestaControl(c) if c.request_id == "int-1" && c.subtype == "success"
    )));
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, EventoClaude::Asistente(m) if m.abortado))
    );
    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoClaude::Usuario(u)
            if u.bloques.iter().any(|b| matches!(b, BloqueUsuario::Texto { texto } if texto == "[Request interrupted by user]"))
    )));
    match eventos.last().expect("resultado cancelar") {
        EventoClaude::Resultado(r) => {
            assert_eq!(r.subtype, "error_during_execution");
            assert!(r.es_error);
            assert_eq!(r.terminal_reason.as_deref(), Some("aborted_streaming"));
            assert!(!r.errores.is_empty());
        }
        otro => panic!("esperaba Resultado de error, llegó {otro:?}"),
    }
}

#[test]
fn fixtures_no_contienen_datos_sensibles() {
    // Se inspeccionan las cadenas ya decodificadas (claves y valores, a
    // cualquier profundidad), no el texto crudo del JSON.
    fn revisar(v: &Value, nombre: &str) {
        let prohibidos = [
            "appdata",
            "c:\\users\\",
            "c:/users/",
            "/home/",
            "/users/",
            "@",
        ];
        let comprobar = |s: &str| {
            let minus = s.to_ascii_lowercase().replace("\\\\", "\\");
            for p in prohibidos {
                assert!(
                    !minus.contains(p),
                    "el fixture {nombre} contiene dato sensible prohibido: {p}"
                );
            }
        };
        match v {
            Value::String(s) => {
                comprobar(s);
                // Cadenas que a su vez contienen JSON.
                if let Ok(interno) = serde_json::from_str::<Value>(s) {
                    revisar(&interno, nombre);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| revisar(x, nombre)),
            Value::Object(m) => {
                for (k, x) in m {
                    comprobar(k);
                    revisar(x, nombre);
                }
            }
            _ => {}
        }
    }

    for nombre in [
        "simple.ndjson",
        "permiso.ndjson",
        "aprobacion-allow.log",
        "aprobacion-deny.log",
        "cancelar.log",
    ] {
        let texto = leer_fixture(nombre);
        for linea in texto.lines() {
            if linea.trim().is_empty() {
                continue;
            }
            if linea.starts_with("## ") {
                // Las líneas de metadatos son texto libre: se revisan como cadena.
                revisar(&Value::String(linea.to_owned()), nombre);
                continue;
            }
            let cuerpo = linea
                .strip_prefix("<< ")
                .or_else(|| linea.strip_prefix(">> "))
                .unwrap_or(linea);
            let v: Value = serde_json::from_str(cuerpo).expect("JSON válido en fixture");
            revisar(&v, nombre);
            if v["type"] == "system" && v["subtype"] == "init" {
                assert_eq!(v["cwd"], "C:\\repo", "cwd saneado en {nombre}");
                assert!(
                    v["tools"].as_array().is_some_and(|a| a.len() <= 5),
                    "lista tools reducida en {nombre}"
                );
            }
        }
    }
}

// Ciclo de vida de sesión y manejo de líneas no JSON.

#[tokio::test]
async fn e2e_turno_simple_reproduce_fixture() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_reproducir("simple.ndjson")))
        .await
        .expect("iniciar");
    assert!(sesion.pid().is_some());
    assert!(!sesion.turno_activo());

    let envio = con_limite(sesion.enviar_mensaje("responde listo", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    assert_eq!(envio, EstadoEnvio::Enviado);
    assert!(sesion.turno_activo());

    let mut deltas = String::new();
    let mut vio_resultado = false;
    while let Some(ev) = con_limite(sesion.siguiente_evento())
        .await
        .expect("siguiente evento")
    {
        match ev {
            EventoClaude::EventoStream(se) => {
                if let DeltaStream::ContentBlockDelta {
                    delta: DeltaBloque::Texto { texto },
                    ..
                } = se.evento
                {
                    deltas.push_str(&texto);
                }
            }
            EventoClaude::Resultado(r) => {
                assert!(!r.es_error);
                assert_eq!(r.resultado.as_deref(), Some("listo"));
                vio_resultado = true;
                break;
            }
            _ => {}
        }
    }

    assert!(vio_resultado);
    assert_eq!(deltas, "listo");
    assert!(!sesion.turno_activo());
    assert_eq!(
        sesion.session_id(),
        Some("00000000-0000-4000-8000-000000000003")
    );

    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito());

    let tras_cierre = sesion.enviar_mensaje("otro", ModoEnvio::Seguir).await;
    assert!(matches!(tras_cierre, Err(ErrorClaude::SesionTerminada)));
}

#[tokio::test]
async fn e2e_linea_cruda_y_evento_desconocido_no_rompen_sesion() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba("crudo_y_desconocido")))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("hola", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut recibidos = Vec::new();
    while let Some(ev) = con_limite(sesion.siguiente_evento())
        .await
        .expect("leer evento")
    {
        recibidos.push(ev);
    }

    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoClaude::LineaCruda(s) if s == "advertencia no json en stdout"
    )));
    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoClaude::Desconocido(v) if v["type"] == "evento_futuro"
    )));
    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoClaude::Desconocido(v) if v["type"] == "system" && v["subtype"] == "subtipo_futuro"
    )));
    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoClaude::Resultado(r) if !r.es_error && r.resultado.as_deref() == Some("ok")
    )));
    // Tras EOF la sesión queda marcada como terminada.
    assert!(matches!(
        sesion.enviar_mensaje("tarde", ModoEnvio::Seguir).await,
        Err(ErrorClaude::SesionTerminada)
    ));
}

// Flujo de aprobaciones interactivas (allow / deny) y límites.

#[tokio::test]
async fn e2e_aprobacion_allow_con_fixture() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_reproducir(
        "aprobacion-allow.log",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("crea allow.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut solicitud_id = None;
    let mut vio_tool_result = false;
    let mut vio_resultado = false;

    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoClaude::SolicitudAprobacion(req) => {
                assert_eq!(req.tool_name, "Write");
                assert_eq!(sesion.aprobaciones_pendientes(), 1);
                solicitud_id = Some(req.request_id.clone());

                con_limite(sesion.responder_aprobacion(
                    &req.request_id,
                    DecisionAprobacion::Permitir {
                        entrada_actualizada: None,
                    },
                ))
                .await
                .expect("permitir");
                assert_eq!(sesion.aprobaciones_pendientes(), 0);

                // Doble respuesta sobre el mismo request_id debe rechazarse.
                let doble = sesion
                    .responder_aprobacion(
                        &req.request_id,
                        DecisionAprobacion::Permitir {
                            entrada_actualizada: None,
                        },
                    )
                    .await;
                assert!(matches!(doble, Err(ErrorClaude::AprobacionDesconocida(_))));
            }
            EventoClaude::Usuario(u) => {
                if u.bloques.iter().any(|b| {
                    matches!(
                        b,
                        BloqueUsuario::ResultadoHerramienta {
                            es_error: false,
                            ..
                        }
                    )
                }) {
                    vio_tool_result = true;
                }
            }
            EventoClaude::Resultado(r) => {
                assert!(!r.es_error);
                assert!(r.permisos_denegados.is_empty());
                vio_resultado = true;
                break;
            }
            _ => {}
        }
    }

    assert!(solicitud_id.is_some());
    assert!(vio_tool_result);
    assert!(vio_resultado);
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito());
}

#[tokio::test]
async fn e2e_aprobacion_deny_con_fixture() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_reproducir(
        "aprobacion-deny.log",
    )))
    .await
    .expect("iniciar");

    // Responder a un id inexistente falla siempre.
    assert!(matches!(
        sesion
            .responder_aprobacion(
                "inexistente",
                DecisionAprobacion::Denegar {
                    mensaje: "no".to_string(),
                },
            )
            .await,
        Err(ErrorClaude::AprobacionDesconocida(_))
    ));

    con_limite(sesion.enviar_mensaje("crea deny.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_rechazo = false;
    let mut vio_denials = false;

    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoClaude::SolicitudAprobacion(req) => {
                con_limite(sesion.responder_aprobacion(
                    &req.request_id,
                    DecisionAprobacion::Denegar {
                        mensaje: "El usuario rechazó la acción.".to_string(),
                    },
                ))
                .await
                .expect("denegar");
            }
            EventoClaude::Usuario(u) => {
                if u.bloques.iter().any(|b| {
                    matches!(
                        b,
                        BloqueUsuario::ResultadoHerramienta { es_error: true, .. }
                    )
                }) {
                    vio_rechazo = true;
                }
            }
            EventoClaude::Resultado(r) => {
                assert!(!r.es_error);
                assert_eq!(r.permisos_denegados.len(), 1);
                assert_eq!(r.permisos_denegados[0].tool_name, "Write");
                vio_denials = true;
                break;
            }
            _ => {}
        }
    }

    assert!(vio_rechazo);
    assert!(vio_denials);
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito());
}

#[tokio::test]
async fn e2e_limite_aprobaciones_pendientes() {
    let mut cfg = config_prueba("tormenta_aprobaciones");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_CANTIDAD"),
        OsString::from((MAX_APROBACIONES_PENDIENTES + 5).to_string()),
    ));
    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    for _ in 0..MAX_APROBACIONES_PENDIENTES {
        let ev = con_limite(sesion.siguiente_evento())
            .await
            .expect("dentro del límite");
        assert!(matches!(ev, Some(EventoClaude::SolicitudAprobacion(_))));
    }
    assert_eq!(
        sesion.aprobaciones_pendientes(),
        MAX_APROBACIONES_PENDIENTES
    );

    let excedido = con_limite(sesion.siguiente_evento()).await;
    assert!(matches!(
        excedido,
        Err(ErrorClaude::DemasiadasAprobaciones {
            maximo: MAX_APROBACIONES_PENDIENTES
        })
    ));

    let _ = con_limite(sesion.cancelar()).await.expect("cancelar");
}

// Una aprobación que no cabe se deniega en lugar de dejar al CLI esperando.
#[tokio::test]
async fn e2e_aprobacion_sobre_el_limite_se_deniega() {
    let mut cfg = config_prueba("tormenta_aprobaciones");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_CANTIDAD"),
        OsString::from((MAX_APROBACIONES_PENDIENTES + 1).to_string()),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_ESPERA_DENY"),
        OsString::from(format!("req-tormenta-{MAX_APROBACIONES_PENDIENTES}")),
    ));
    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    for _ in 0..MAX_APROBACIONES_PENDIENTES {
        let ev = con_limite(sesion.siguiente_evento())
            .await
            .expect("dentro del límite");
        assert!(matches!(ev, Some(EventoClaude::SolicitudAprobacion(_))));
    }
    assert!(matches!(
        con_limite(sesion.siguiente_evento()).await,
        Err(ErrorClaude::DemasiadasAprobaciones { .. })
    ));
    assert_eq!(
        sesion.aprobaciones_pendientes(),
        MAX_APROBACIONES_PENDIENTES
    );
    // El CLI recibió la denegación de la solicitud que no cupo.
    match con_limite(sesion.siguiente_evento()).await {
        Ok(Some(EventoClaude::Resultado(r))) => {
            assert_eq!(
                r.resultado.as_deref(),
                Some(format!("deny:req-tormenta-{MAX_APROBACIONES_PENDIENTES}").as_str())
            );
        }
        otro => panic!("se esperaba el resultado con la denegación, llegó {otro:?}"),
    }
    let _ = con_limite(sesion.cancelar()).await.expect("cancelar");
}

// Interrupción de turno frente a cancelación del árbol de procesos.

#[tokio::test]
async fn e2e_interrumpir_turno_con_fixture() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_reproducir("cancelar.log")))
        .await
        .expect("iniciar");

    // Sin turno activo no se puede interrumpir.
    assert!(matches!(
        sesion.interrumpir_turno().await,
        Err(ErrorClaude::SinTurnoActivo)
    ));

    con_limite(sesion.enviar_mensaje("cuenta del 1 al 300", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut id_interrupcion = None;
    let mut vio_ack = false;
    let mut vio_marca_usuario = false;
    let mut vio_resultado_error = false;

    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoClaude::Asistente(_) if id_interrupcion.is_none() => {
                // Encola un seguimiento para verificar que interrumpir limpia la cola.
                let encolado = con_limite(sesion.enviar_mensaje("no correr", ModoEnvio::Seguir))
                    .await
                    .expect("encolar");
                assert_eq!(encolado, EstadoEnvio::Encolado { posicion: 1 });
                assert_eq!(sesion.pendientes_seguimiento(), 1);

                let rid = con_limite(sesion.interrumpir_turno())
                    .await
                    .expect("interrumpir");
                assert!(!rid.trim().is_empty());
                assert_eq!(sesion.pendientes_seguimiento(), 0);
                id_interrupcion = Some(rid);
            }
            EventoClaude::RespuestaControl(resp) => {
                if Some(resp.request_id.as_str()) == id_interrupcion.as_deref()
                    && resp.subtype == "success"
                {
                    vio_ack = true;
                }
            }
            EventoClaude::Usuario(u) => {
                if u.bloques.iter().any(|b| {
                    matches!(b, BloqueUsuario::Texto { texto } if texto == "[Request interrupted by user]")
                }) {
                    vio_marca_usuario = true;
                }
            }
            EventoClaude::Resultado(r) => {
                assert!(r.es_error);
                assert_eq!(r.subtype, "error_during_execution");
                vio_resultado_error = true;
                break;
            }
            _ => {}
        }
    }

    assert!(vio_ack);
    assert!(vio_marca_usuario);
    assert!(vio_resultado_error);
    assert!(!sesion.turno_activo());
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert_eq!(term.codigo, Some(1));
}

// Un seguimiento aceptado después de interrumpir se envía al cerrar el turno.
#[tokio::test]
async fn e2e_seguimiento_tras_interrumpir_se_envia_al_terminar_el_turno() {
    let mut cfg = config_reproducir("cancelar.log");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_SEGUIMIENTO"),
        OsString::from("1"),
    ));
    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("cuenta del 1 al 300", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut interrumpido = false;
    let mut resultados = 0;
    let mut texto_final = None;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoClaude::Asistente(_) if !interrumpido => {
                con_limite(sesion.interrumpir_turno())
                    .await
                    .expect("interrumpir");
                let estado = con_limite(sesion.enviar_mensaje("despues", ModoEnvio::Seguir))
                    .await
                    .expect("encolar");
                assert_eq!(estado, EstadoEnvio::Encolado { posicion: 1 });
                interrumpido = true;
            }
            EventoClaude::Resultado(r) => {
                resultados += 1;
                if resultados == 1 {
                    assert!(r.es_error);
                    assert_eq!(sesion.pendientes_seguimiento(), 0);
                    assert!(sesion.turno_activo(), "el seguimiento abre un turno nuevo");
                } else {
                    texto_final = r.resultado;
                    break;
                }
            }
            _ => {}
        }
    }
    assert_eq!(texto_final.as_deref(), Some("seguimiento: despues"));
    let _ = con_limite(sesion.cancelar()).await;
}

// Si la interrupción no se puede escribir, la cola de seguimiento se conserva.
#[tokio::test]
async fn e2e_interrupcion_fallida_conserva_la_cola() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba("result_y_salir")))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    con_limite(sesion.enviar_mensaje("segundo", ModoEnvio::Seguir))
        .await
        .expect("encolar");
    esperar_terminacion(&sesion).await;

    assert!(matches!(
        con_limite(sesion.interrumpir_turno()).await,
        Err(ErrorClaude::Io(_))
    ));
    assert_eq!(sesion.pendientes_seguimiento(), 1);
    let _ = con_limite(sesion.cancelar()).await;
}

// Perder una línea enorme con un turno activo puede haber perdido su `result`.
#[tokio::test]
async fn e2e_linea_enorme_con_turno_activo_deja_la_sesion_sin_escritura() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba("result_enorme")))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    assert!(matches!(
        con_limite(sesion.siguiente_evento()).await,
        Err(ErrorClaude::Protocolo(_))
    ));
    assert!(!sesion.turno_activo());
    assert!(matches!(
        sesion.enviar_mensaje("otro", ModoEnvio::Seguir).await,
        Err(ErrorClaude::SesionTerminada)
    ));
    let _ = con_limite(sesion.cancelar()).await;
}

#[tokio::test]
async fn e2e_cancelar_proceso_terco_mata_el_arbol() {
    let dir = tempfile::tempdir().expect("directorio temporal");
    let latido = dir.path().join("latido");
    let mut cfg = config_prueba("terco");
    cfg.plazo_amable = Some(Duration::from_millis(250));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_LATIDO"),
        latido.clone().into_os_string(),
    ));

    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("trabaja", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let init = con_limite(sesion.siguiente_evento())
        .await
        .expect("init")
        .expect("evento init");
    assert!(matches!(init, EventoClaude::SistemaInit(_)));

    // El nieto está vivo: su archivo de latidos crece.
    let tam = |ruta: &Path| std::fs::metadata(ruta).map(|m| m.len()).unwrap_or(0);
    let espera = Instant::now();
    while tam(&latido) < 3 {
        assert!(
            espera.elapsed() < Duration::from_secs(15),
            "el nieto nunca empezó a latir"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let inicio = Instant::now();
    let term = con_limite(sesion.cancelar()).await.expect("cancelar");
    assert!(term.forzada);
    assert!(!term.exito());
    assert!(inicio.elapsed() >= Duration::from_millis(200));
    assert!(inicio.elapsed() < Duration::from_secs(5));
    assert!(!sesion.turno_activo());
    assert!(matches!(
        sesion.enviar_mensaje("despues", ModoEnvio::Seguir).await,
        Err(ErrorClaude::SesionTerminada)
    ));

    // El nieto también murió: el archivo de latidos dejó de crecer.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let antes = tam(&latido);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(antes, tam(&latido), "el nieto sigue vivo tras cancelar");
}

// Capacidades declaradas, steering no soportado y cola de seguimiento.

#[tokio::test]
async fn capacidades_y_rechazo_de_steering() {
    assert_eq!(
        capacidades(),
        Capacidades {
            aprobaciones: true,
            streaming_parcial: true,
            interrupcion_turno: true,
            steering: false,
            follow_up: true,
            reanudar_sesion: true,
        }
    );

    let mut sesion = con_limite(SesionClaude::iniciar(config_reproducir("simple.ndjson")))
        .await
        .expect("iniciar");
    let res = sesion
        .enviar_mensaje("intervenir", ModoEnvio::Dirigir)
        .await;
    assert!(matches!(
        res,
        Err(ErrorClaude::CapacidadNoSoportada("steering"))
    ));
    let _ = con_limite(sesion.cancelar()).await.expect("cancelar");
}

#[tokio::test]
async fn e2e_followup_encolado_se_despacha_tras_result_y_respeta_limite() {
    // Parte 1: cola llena al superar MAX_COLA_SEGUIMIENTO durante un turno activo.
    let mut cfg_limite = config_prueba("terco");
    cfg_limite.plazo_amable = Some(Duration::from_millis(100));
    let mut sesion_limite = con_limite(SesionClaude::iniciar(cfg_limite))
        .await
        .expect("iniciar");
    con_limite(sesion_limite.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar primero");
    let _ = con_limite(sesion_limite.siguiente_evento())
        .await
        .expect("init");
    for i in 1..=MAX_COLA_SEGUIMIENTO {
        let est = con_limite(sesion_limite.enviar_mensaje(format!("cola {i}"), ModoEnvio::Seguir))
            .await
            .expect("encolar dentro del límite");
        assert_eq!(est, EstadoEnvio::Encolado { posicion: i });
    }
    assert!(matches!(
        sesion_limite
            .enviar_mensaje("desborda", ModoEnvio::Seguir)
            .await,
        Err(ErrorClaude::ColaLlena {
            maximo: MAX_COLA_SEGUIMIENTO
        })
    ));
    let _ = con_limite(sesion_limite.cancelar())
        .await
        .expect("cancelar");

    // Parte 2: despacho automático solo después del `result` del turno 1.
    // Usa `aprobacion-allow.log` + AETHER_PRUEBA_SEGUIMIENTO=1: si el adaptador
    // escribiera el seguimiento antes del `result`, el binario auxiliar fallaría
    // al leer un `user` donde espera el `control_response`.
    let mut cfg = config_reproducir("aprobacion-allow.log");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_SEGUIMIENTO"),
        OsString::from("1"),
    ));

    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar");
    assert_eq!(
        con_limite(sesion.enviar_mensaje("primer turno", ModoEnvio::Seguir))
            .await
            .expect("turno 1"),
        EstadoEnvio::Enviado
    );

    let mut resultados = Vec::new();
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoClaude::SolicitudAprobacion(req) => {
                let encolado =
                    con_limite(sesion.enviar_mensaje("segundo turno", ModoEnvio::Seguir))
                        .await
                        .expect("encolar seguimiento");
                assert_eq!(encolado, EstadoEnvio::Encolado { posicion: 1 });
                assert_eq!(sesion.pendientes_seguimiento(), 1);

                con_limite(sesion.responder_aprobacion(
                    &req.request_id,
                    DecisionAprobacion::Permitir {
                        entrada_actualizada: None,
                    },
                ))
                .await
                .expect("permitir");
            }
            EventoClaude::Resultado(r) => {
                resultados.push(r);
                if resultados.len() == 1 {
                    // Al completar el turno 1, el seguimiento ya se despachó.
                    assert_eq!(sesion.pendientes_seguimiento(), 0);
                    assert!(sesion.turno_activo());
                } else {
                    break;
                }
            }
            _ => {}
        }
    }

    assert_eq!(resultados.len(), 2);
    assert!(!resultados[0].es_error);
    assert!(!resultados[1].es_error);
    assert_eq!(
        resultados[1].resultado.as_deref(),
        Some("seguimiento: segundo turno")
    );
    assert!(!sesion.turno_activo());
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito());
}

// Identificadores del subproceso: fail-closed ante control o longitud excesiva.

#[test]
fn identificadores_con_control_o_demasiado_largos_se_rechazan() {
    let control = char::from(27u8);
    let solicitud = |request_id: String, tool_name: String| {
        json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": tool_name,
                "input": {"file_path": "x"}
            }
        })
    };
    let respuesta = |request_id: String| {
        json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request_id}
        })
    };

    let casos = [
        solicitud(format!("req{control}[2J"), "Write".to_string()),
        solicitud("req-1".to_string(), format!("Wri{control}te")),
        solicitud("req\n2".to_string(), "Write".to_string()),
        solicitud("r".repeat(257), "Write".to_string()),
        solicitud("req-1".to_string(), "t".repeat(257)),
        respuesta(format!("req{control}[2J")),
        respuesta("r".repeat(257)),
    ];
    for caso in casos {
        match decodificar_valor(caso) {
            Err(ErrorClaude::Protocolo(msg)) => {
                assert!(!msg.contains(control), "el error no debe reflejar el valor");
            }
            otro => panic!("se esperaba error de protocolo, llegó {otro:?}"),
        }
    }

    // Caracteres de formato bidi o invisibles.
    for c in [
        '\u{00AD}',
        '\u{061C}',
        '\u{200B}',
        '\u{200F}',
        '\u{2028}',
        '\u{2029}',
        '\u{202A}',
        '\u{202E}',
        '\u{2060}',
        '\u{2064}',
        '\u{2066}',
        '\u{2069}',
        '\u{206F}',
        '\u{FEFF}',
        '\u{180E}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{E0000}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{E0100}',
        '\u{E01EF}',
    ] {
        for caso in [
            solicitud(format!("req{c}1"), "Write".to_string()),
            respuesta(format!("req{c}1")),
        ] {
            match decodificar_valor(caso) {
                Err(ErrorClaude::Protocolo(msg)) => {
                    assert!(!msg.contains(c), "el error no debe reflejar el valor");
                }
                otro => panic!("se esperaba error para U+{:04X}, llegó {otro:?}", c as u32),
            }
        }
    }

    // En el límite exacto sigue aceptándose.
    let ok = solicitud("r".repeat(256), "t".repeat(256));
    assert!(matches!(
        decodificar_valor(ok),
        Ok(EventoClaude::SolicitudAprobacion(_))
    ));
}

// Los identificadores se validan igual al codificar que al decodificar.
#[test]
fn codificar_rechaza_los_mismos_identificadores_que_decodificar() {
    let invalidos = [
        "r".repeat(257),
        format!("req{}[2J", char::from(27u8)),
        "req\n1".to_string(),
        "req\u{202E}1".to_string(),
        "req\u{200B}1".to_string(),
        String::new(),
    ];
    for id in &invalidos {
        assert!(matches!(
            codificar_inicializacion(id),
            Err(ErrorClaude::EntradaInvalida(_))
        ));
        assert!(matches!(
            codificar_interrupcion(id),
            Err(ErrorClaude::EntradaInvalida(_))
        ));
    }
    // Un identificador válido en el límite se conserva sin reescribirse y su
    // respuesta se puede decodificar.
    let id = "r".repeat(256);
    let solicitud = codificar_inicializacion(&id).expect("válido");
    assert_eq!(solicitud["request_id"], id.as_str());
    let respuesta = json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": id}
    });
    assert!(matches!(
        decodificar_valor(respuesta),
        Ok(EventoClaude::RespuestaControl(c)) if c.request_id == id
    ));
}

/// Espera, con plazo, a que el subproceso de la sesión haya terminado.
async fn esperar_terminacion(sesion: &SesionClaude) {
    let inicio = std::time::Instant::now();
    while sesion.terminacion_actual().is_none() {
        assert!(
            inicio.elapsed() < Duration::from_secs(20),
            "el binario de prueba no terminó"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Seguimiento encolado: no se pierde si falla la escritura tras el `result`.

#[tokio::test]
async fn e2e_fallo_al_despachar_seguimiento_conserva_cola_y_devuelve_resultado() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba("result_y_salir")))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    assert_eq!(
        con_limite(sesion.enviar_mensaje("segundo", ModoEnvio::Seguir))
            .await
            .expect("encolar"),
        EstadoEnvio::Encolado { posicion: 1 }
    );
    // Espera a que el binario haya salido (stdin cerrado); su `result` queda
    // ya en el pipe y se lee después.
    esperar_terminacion(&sesion).await;

    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("el resultado debe llegar al llamador");
    assert!(matches!(ev, Some(EventoClaude::Resultado(_))));
    assert_eq!(sesion.pendientes_seguimiento(), 1);
    assert!(!sesion.turno_activo());

    // El error de escritura se reporta en la siguiente interacción.
    assert!(matches!(
        con_limite(sesion.siguiente_evento()).await,
        Err(ErrorClaude::Io(_))
    ));
    assert_eq!(sesion.pendientes_seguimiento(), 1);
    let _ = con_limite(sesion.cancelar()).await;
}

// Tras cancelar, un error de escritura diferido obsoleto no debe aflorar.
#[tokio::test]
async fn e2e_cancelar_descarta_el_error_de_escritura_pendiente() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba("result_y_salir")))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    con_limite(sesion.enviar_mensaje("segundo", ModoEnvio::Seguir))
        .await
        .expect("encolar");
    esperar_terminacion(&sesion).await;
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("resultado");
    assert!(matches!(ev, Some(EventoClaude::Resultado(_))));
    // Queda un error de escritura diferido; cancelar lo descarta.
    let _ = con_limite(sesion.cancelar()).await;
    assert!(matches!(
        con_limite(sesion.siguiente_evento()).await,
        Ok(None)
    ));
}

// Entradas de aprobación demasiado grandes se deniegan sin almacenarlas.

#[tokio::test]
async fn e2e_aprobacion_con_entrada_enorme_se_deniega_sin_guardarla() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba("aprobacion_enorme")))
        .await
        .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vista = false;
    let mut resultado = None;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoClaude::SolicitudAprobacion(_) => {
                panic!("la solicitud enorme no debe quedar pendiente")
            }
            EventoClaude::SolicitudAprobacionRechazada { solicitud, motivo } => {
                vista = true;
                assert_eq!(solicitud.request_id, "req-enorme");
                assert!(motivo.contains("demasiado grande"), "{motivo}");
                assert_eq!(sesion.aprobaciones_pendientes(), 0);
            }
            EventoClaude::Resultado(r) => {
                resultado = r.resultado;
                break;
            }
            _ => {}
        }
    }
    assert!(vista, "el evento se emite igualmente");
    assert_eq!(resultado.as_deref(), Some("deny"));
    assert!(matches!(
        sesion
            .responder_aprobacion(
                "req-enorme",
                DecisionAprobacion::Permitir {
                    entrada_actualizada: None
                }
            )
            .await,
        Err(ErrorClaude::AprobacionDesconocida(_))
    ));
    let _ = con_limite(sesion.cancelar()).await;
}

// Tope opcional del heap de V8 mediante NODE_OPTIONS.

#[test]
fn max_old_space_mb_cero_se_rechaza() {
    let cfg = ConfigClaude {
        max_old_space_mb: Some(0),
        ..ConfigClaude::default()
    };
    assert!(matches!(
        construir_spec(&cfg),
        Err(ErrorClaude::ConfiguracionInvalida(_))
    ));
}

/// Lanza `claude_prueba` en modo `eco_env` y devuelve el `NODE_OPTIONS` que recibió el hijo.
async fn node_options_recibido(
    max_old_space_mb: Option<u32>,
    previo: Option<(&str, &str)>,
) -> Value {
    let mut cfg = config_prueba("eco_env");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_VARS"),
        OsString::from("NODE_OPTIONS"),
    ));
    if let Some((clave, valor)) = previo {
        cfg.env.push((OsString::from(clave), OsString::from(valor)));
    }
    cfg.max_old_space_mb = max_old_space_mb;
    let mut sesion = con_limite(SesionClaude::iniciar(cfg))
        .await
        .expect("iniciar sesión");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("decodificar")
        .expect("evento eco_env");
    let valor = match ev {
        EventoClaude::Desconocido(v) => {
            assert_eq!(v["type"], "prueba_env");
            v["vars"]["NODE_OPTIONS"].clone()
        }
        otro => panic!("se esperaba Desconocido(prueba_env), llegó {otro:?}"),
    };
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");
    valor
}

#[tokio::test]
async fn e2e_node_options_opcional_y_preserva_valor_existente() {
    assert_eq!(node_options_recibido(None, None).await, Value::Null);
    assert_eq!(
        node_options_recibido(Some(2048), None).await,
        json!("--max-old-space-size=2048")
    );
    assert_eq!(
        node_options_recibido(Some(2048), Some(("NODE_OPTIONS", "--enable-source-maps"))).await,
        json!("--enable-source-maps --max-old-space-size=2048")
    );
    assert_eq!(
        node_options_recibido(Some(1536), Some(("NODE_OPTIONS", "   "))).await,
        json!("--max-old-space-size=1536")
    );
    #[cfg(windows)]
    assert_eq!(
        node_options_recibido(Some(2048), Some(("node_options", "--trace-warnings"))).await,
        json!("--trace-warnings --max-old-space-size=2048")
    );
}

#[tokio::test]
async fn aprobacion_fuera_de_turno_se_deniega_sin_retenerla() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba(
        "aprobacion_fuera_de_turno",
    )))
    .await
    .expect("iniciar");

    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("solicitud fuera de turno");
    match &ev {
        EventoClaude::SolicitudAprobacionRechazada { solicitud, motivo } => {
            assert_eq!(solicitud.request_id, "req-fuera");
            assert!(motivo.contains("fuera de turno"), "{motivo}");
        }
        otro => panic!("se esperaba una solicitud rechazada, llegó {otro:?}"),
    }
    assert_eq!(sesion.aprobaciones_pendientes(), 0);
    assert!(matches!(
        con_limite(sesion.responder_aprobacion(
            "req-fuera",
            DecisionAprobacion::Permitir {
                entrada_actualizada: None
            }
        ))
        .await,
        Err(ErrorClaude::AprobacionDesconocida(_))
    ));

    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("respuesta registrada por el agente");
    let EventoClaude::Desconocido(v) = ev else {
        panic!("se esperaba prueba_respuesta, llegó {ev:?}");
    };
    assert_eq!(v["request_id"], "req-fuera");
    assert_eq!(v["behavior"], "deny");
    let _ = con_limite(sesion.cancelar()).await;
}

#[tokio::test]
async fn interrumpir_deniega_y_descarta_las_aprobaciones_pendientes() {
    let mut sesion = con_limite(SesionClaude::iniciar(config_prueba(
        "aprobaciones_e_interrupcion",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    for esperado in ["req-a", "req-b"] {
        match con_limite(sesion.siguiente_evento()).await.expect("evento") {
            Some(EventoClaude::SolicitudAprobacion(sol)) => assert_eq!(sol.request_id, esperado),
            otro => panic!("se esperaba {esperado}, llegó {otro:?}"),
        }
    }
    assert_eq!(sesion.aprobaciones_pendientes(), 2);

    con_limite(sesion.interrumpir_turno())
        .await
        .expect("interrumpir");
    assert_eq!(sesion.aprobaciones_pendientes(), 0);
    assert!(matches!(
        con_limite(sesion.responder_aprobacion(
            "req-a",
            DecisionAprobacion::Permitir {
                entrada_actualizada: None
            }
        ))
        .await,
        Err(ErrorClaude::AprobacionDesconocida(_))
    ));

    // Una solicitud que llega con el turno ya interrumpido tampoco se retiene.
    match con_limite(sesion.siguiente_evento()).await.expect("evento") {
        Some(EventoClaude::SolicitudAprobacionRechazada { solicitud, .. }) => {
            assert_eq!(solicitud.request_id, "req-tarde");
        }
        otro => panic!("se esperaba req-tarde rechazada, llegó {otro:?}"),
    }
    assert_eq!(sesion.aprobaciones_pendientes(), 0);

    let Some(EventoClaude::Desconocido(v)) =
        con_limite(sesion.siguiente_evento()).await.expect("evento")
    else {
        panic!("se esperaba prueba_respuestas");
    };
    assert_eq!(v["interrumpido"], true);
    assert_eq!(v["respuestas"], json!(["req-a:deny", "req-b:deny"]));
    assert_eq!(v["tarde"], "req-tarde:deny");
    let fin = con_limite(sesion.siguiente_evento()).await.expect("evento");
    assert!(matches!(fin, Some(EventoClaude::Resultado(_))), "{fin:?}");
    let _ = con_limite(sesion.cancelar()).await;
}

#[tokio::test]
async fn stderr_reciente_se_sanea() {
    let sesion = con_limite(SesionClaude::iniciar(config_prueba("stderr_sucio")))
        .await
        .expect("iniciar");
    let inicio = Instant::now();
    while !sesion.stderr_reciente().contains("fin") {
        assert!(
            inicio.elapsed() < Duration::from_secs(20),
            "no llegó el stderr: {:?}",
            sesion.stderr_reciente()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        sesion.stderr_reciente(),
        "rojo\taviso\n\u{FFFD}x\u{FFFD}y\nfin\n"
    );
}
