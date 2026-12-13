//! Tests de protocolo y sesión para el adaptador ACP (OpenCode y Antigravity).
//!
//! Los tests de punta a punta usan el binario auxiliar `acp_prueba`
//! (`src/bin/acp_prueba.rs`) junto con las capturas saneadas de
//! `tests/fixtures/acp/`.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_proveedores::acp::{
    AgenteAcp, BloqueContenido, CODIGO_ERROR_TRANSPORTE, CODIGO_METODO_NO_ENCONTRADO, ConfigAcp,
    DecisionPermiso, DetalleActualizacion, ErrorAcp, ErrorRpc, EventoAcp, IdRpc,
    MAX_APROBACIONES_PENDIENTES, MAX_BYTES_PROMPT, MAX_COLA_SEGUIMIENTO, MENSAJE_TRANSPORTE_RED,
    MENSAJE_TRANSPORTE_TIEMPO_AGOTADO, MensajeRpc, PROMPT_CONTINUACION, RazonParada, SesionAcp,
    TipoErrorTransporte, TipoOpcionPermiso, capacidades, clasificar_error_transporte,
    codificar_cancelacion, codificar_error_metodo_no_encontrado, codificar_inicializacion,
    codificar_nueva_sesion, codificar_prompt, codificar_respuesta_permiso, construir_spec,
    decodificar_respuesta_inicializacion, decodificar_respuesta_nueva_sesion,
    decodificar_respuesta_prompt, decodificar_str, decodificar_valor, sanear_urls,
};
use aether_proveedores::{Capacidades, EstadoEnvio, ModoEnvio};
use serde_json::{Value, json};

const BIN_PRUEBA: &str = env!("CARGO_BIN_EXE_acp_prueba");

fn ruta_fixture(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("acp")
        .join(nombre)
}

fn leer_fixture(nombre: &str) -> String {
    std::fs::read_to_string(ruta_fixture(nombre)).expect("leer fixture")
}

fn config_prueba(agente: AgenteAcp, modo: &str) -> ConfigAcp {
    let mut cfg = ConfigAcp::con_agente(agente);
    cfg.programa = OsString::from(BIN_PRUEBA);
    cfg.env
        .push((OsString::from("AETHER_PRUEBA_MODO"), OsString::from(modo)));
    cfg
}

fn config_reproducir(agente: AgenteAcp, fixture: &str) -> ConfigAcp {
    let mut cfg = config_prueba(agente, "reproducir");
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

async fn esperar_terminacion(sesion: &SesionAcp) {
    let inicio = Instant::now();
    while sesion.terminacion_actual().is_none() {
        assert!(
            inicio.elapsed() < Duration::from_secs(20),
            "el binario de prueba no terminó"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Configuración, comando oficial y aislamiento del proceso.

#[test]
fn configuracion_agentes_y_argumentos() {
    let oc = ConfigAcp::opencode();
    assert_eq!(oc.agente, AgenteAcp::OpenCode);
    assert_eq!(oc.programa, OsString::from("opencode"));
    assert_eq!(oc.argumentos().expect("args opencode"), vec!["acp"]);

    let agy = ConfigAcp::antigravity();
    assert_eq!(agy.agente, AgenteAcp::Antigravity);
    assert_eq!(agy.programa, OsString::from("agy"));
    assert_eq!(agy.argumentos().expect("args antigravity"), vec!["acp"]);
}

#[test]
fn configuracion_rechaza_entradas_invalidas() {
    let sin_programa = ConfigAcp {
        programa: OsString::from(""),
        ..ConfigAcp::opencode()
    };
    assert!(matches!(
        construir_spec(&sin_programa),
        Err(ErrorAcp::ConfiguracionInvalida(_))
    ));

    let programa_nulo = ConfigAcp {
        programa: OsString::from("opencode\0malo"),
        ..ConfigAcp::opencode()
    };
    assert!(matches!(
        construir_spec(&programa_nulo),
        Err(ErrorAcp::ConfiguracionInvalida(_))
    ));

    for cwd_malo in ["", "relativa", "./proyecto", "sub/dir"] {
        let cfg = ConfigAcp {
            cwd: Some(PathBuf::from(cwd_malo)),
            ..ConfigAcp::opencode()
        };
        assert!(
            matches!(
                construir_spec(&cfg),
                Err(ErrorAcp::ConfiguracionInvalida(_))
            ),
            "debió rechazar cwd={cwd_malo:?}"
        );
    }

    let env_clave_invalida = ConfigAcp {
        env: vec![(OsString::from("MAL=CLAVE"), OsString::from("1"))],
        ..ConfigAcp::opencode()
    };
    assert!(matches!(
        construir_spec(&env_clave_invalida),
        Err(ErrorAcp::ConfiguracionInvalida(_))
    ));

    let env_valor_nulo = ConfigAcp {
        env: vec![(OsString::from("OK"), OsString::from("a\0b"))],
        ..ConfigAcp::antigravity()
    };
    assert!(matches!(
        construir_spec(&env_valor_nulo),
        Err(ErrorAcp::ConfiguracionInvalida(_))
    ));
}

#[tokio::test]
async fn e2e_aislamiento_entorno_y_rechazo_ruta_relativa() {
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());

    let mut cfg = config_prueba(AgenteAcp::OpenCode, "eco_env");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_VARS"),
        OsString::from("CARGO_MANIFEST_DIR,AETHER_EXPLICITA"),
    ));
    cfg.env
        .push((OsString::from("AETHER_EXPLICITA"), OsString::from("ok")));

    let mut sesion = con_limite(SesionAcp::iniciar(cfg))
        .await
        .expect("iniciar sesión");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("decodificar")
        .expect("evento eco_env");
    match ev {
        EventoAcp::Desconocido(v) => {
            assert_eq!(v["method"], "prueba/env");
            assert!(
                v["params"]["vars"]["CARGO_MANIFEST_DIR"].is_null(),
                "no debe heredarse entorno fuera de la lista blanca: {v}"
            );
            assert_eq!(v["params"]["vars"]["AETHER_EXPLICITA"], "ok");
        }
        otro => panic!("se esperaba Desconocido(prueba/env), llegó {otro:?}"),
    }
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");

    let relativa = ConfigAcp {
        programa: OsString::from("./acp_prueba"),
        ..ConfigAcp::opencode()
    };
    assert!(SesionAcp::iniciar(relativa).await.is_err());
}

#[tokio::test]
async fn e2e_argumentos_y_cwd_llegan_al_proceso() {
    let dir = tempfile::tempdir().expect("directorio temporal");
    let mut cfg = config_prueba(AgenteAcp::Antigravity, "eco_args");
    cfg.cwd = Some(dir.path().to_path_buf());

    let mut sesion = con_limite(SesionAcp::iniciar(cfg)).await.expect("iniciar");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("debe llegar prueba/args");
    match ev {
        EventoAcp::Desconocido(v) => {
            assert_eq!(v["method"], "prueba/args");
            assert_eq!(v["params"]["args"], json!(["acp"]));
            let cwd_hijo = PathBuf::from(v["params"]["cwd"].as_str().expect("cwd"));
            let cwd_sesion = PathBuf::from(v["params"]["sessionCwd"].as_str().expect("sessionCwd"));
            let esperado = dir.path().canonicalize().expect("canonicalizar tempdir");
            assert_eq!(cwd_hijo.canonicalize().expect("canonicalizar"), esperado);
            assert_eq!(cwd_sesion.canonicalize().expect("canonicalizar"), esperado);
        }
        otro => panic!("se esperaba prueba/args, llegó {otro:?}"),
    }
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");
}

// Codificación JSON-RPC 2.0 del cliente hacia stdin.

#[test]
fn codificar_mensajes_jsonrpc() {
    assert_eq!(
        codificar_inicializacion(&IdRpc::Numero(1)).expect("initialize"),
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false
                }
            }
        })
    );

    let cwd_absoluto = std::env::temp_dir();
    let cwd_absoluto = cwd_absoluto.to_str().expect("temp_dir UTF-8");
    assert_eq!(
        codificar_nueva_sesion(&IdRpc::Numero(2), cwd_absoluto).expect("session/new"),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": cwd_absoluto,
                "mcpServers": []
            }
        })
    );
    for invalido in ["   ", "proyecto", "./proyecto"] {
        assert!(
            matches!(
                codificar_nueva_sesion(&IdRpc::Numero(2), invalido),
                Err(ErrorAcp::EntradaInvalida(_))
            ),
            "cwd {invalido:?}"
        );
    }

    assert_eq!(
        codificar_prompt(&IdRpc::Numero(3), "ses_1", "hola mundo").expect("session/prompt"),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "ses_1",
                "prompt": [{"type": "text", "text": "hola mundo"}]
            }
        })
    );
    assert!(matches!(
        codificar_prompt(&IdRpc::Numero(3), "ses_1", " \n\t "),
        Err(ErrorAcp::EntradaInvalida(_))
    ));
    let enorme = "a".repeat(MAX_BYTES_PROMPT + 1);
    assert!(matches!(
        codificar_prompt(&IdRpc::Numero(3), "ses_1", &enorme),
        Err(ErrorAcp::EntradaInvalida(_))
    ));

    let cancel = codificar_cancelacion("ses_1").expect("session/cancel");
    assert!(cancel.get("id").is_none());
    assert_eq!(
        cancel,
        json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": "ses_1"}
        })
    );
    assert!(matches!(
        codificar_cancelacion("  "),
        Err(ErrorAcp::EntradaInvalida(_))
    ));

    // Respuesta a permiso con id numérico.
    assert_eq!(
        codificar_respuesta_permiso(
            &IdRpc::Numero(0),
            &DecisionPermiso::Seleccionar {
                option_id: "once".to_string()
            },
        )
        .expect("permiso numérico"),
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "result": {
                "outcome": {"outcome": "selected", "optionId": "once"}
            }
        })
    );

    // Respuesta a permiso con id texto preservado tal cual.
    assert_eq!(
        codificar_respuesta_permiso(
            &IdRpc::Texto("1".to_string()),
            &DecisionPermiso::Seleccionar {
                option_id: "allow".to_string()
            },
        )
        .expect("permiso texto"),
        json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": {
                "outcome": {"outcome": "selected", "optionId": "allow"}
            }
        })
    );

    // Respuesta a permiso cancelado.
    assert_eq!(
        codificar_respuesta_permiso(&IdRpc::Texto("1".to_string()), &DecisionPermiso::Cancelar)
            .expect("permiso cancelado"),
        json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": {
                "outcome": {"outcome": "cancelled"}
            }
        })
    );
    assert!(matches!(
        codificar_respuesta_permiso(&IdRpc::Texto("".to_string()), &DecisionPermiso::Cancelar),
        Err(ErrorAcp::EntradaInvalida(_))
    ));
    assert!(matches!(
        codificar_respuesta_permiso(
            &IdRpc::Numero(0),
            &DecisionPermiso::Seleccionar {
                option_id: "   ".to_string()
            }
        ),
        Err(ErrorAcp::EntradaInvalida(_))
    ));

    // Error -32601 preservando id numérico o texto.
    assert_eq!(
        codificar_error_metodo_no_encontrado(&IdRpc::Numero(77), "método no soportado")
            .expect("error numérico"),
        json!({
            "jsonrpc": "2.0",
            "id": 77,
            "error": {"code": CODIGO_METODO_NO_ENCONTRADO, "message": "método no soportado"}
        })
    );
    assert_eq!(
        codificar_error_metodo_no_encontrado(
            &IdRpc::Texto("term-1".to_string()),
            "método no soportado"
        )
        .expect("error texto"),
        json!({
            "jsonrpc": "2.0",
            "id": "term-1",
            "error": {"code": -32601, "message": "método no soportado"}
        })
    );
}

// Decodificación JSON-RPC 2.0 tolerante y fail-closed.

#[test]
fn decodificar_actualizaciones_y_desconocidos() {
    let notif_futura = json!({
        "jsonrpc": "2.0",
        "method": "agente/evento_futuro",
        "params": {"valor": 7}
    });
    assert_eq!(
        decodificar_valor(notif_futura.clone()).expect("notificación desconocida"),
        MensajeRpc::Desconocido(notif_futura)
    );

    let update_futuro = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "ses_1",
            "update": {"sessionUpdate": "nuevo_tipo_v2", "dato": [1, 2]}
        }
    });
    assert_eq!(
        decodificar_valor(update_futuro.clone()).expect("update desconocido"),
        MensajeRpc::Desconocido(update_futuro)
    );

    let chunk_con_extra = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "ses_1",
            "campoExtra": true,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "msg_1",
                "campoNuevo": 99,
                "content": {"type": "text", "text": "hola"}
            }
        }
    });
    match decodificar_valor(chunk_con_extra).expect("chunk con extra") {
        MensajeRpc::ActualizacionSesion(act) => {
            assert_eq!(act.session_id, "ses_1");
            assert_eq!(
                act.detalle,
                DetalleActualizacion::FragmentoMensaje {
                    message_id: Some("msg_1".to_string()),
                    contenido: BloqueContenido::Texto {
                        texto: "hola".to_string()
                    },
                }
            );
        }
        otro => panic!("esperaba ActualizacionSesion, llegó {otro:?}"),
    }

    let peticion_fs = json!({
        "jsonrpc": "2.0",
        "id": "fs-1",
        "method": "fs/read_text_file",
        "params": {"path": "C:/proyecto/a.txt"}
    });
    match decodificar_valor(peticion_fs).expect("petición no soportada") {
        MensajeRpc::PeticionNoSoportada { id, metodo, params } => {
            assert_eq!(id, IdRpc::Texto("fs-1".to_string()));
            assert_eq!(metodo, "fs/read_text_file");
            assert_eq!(params["path"], "C:/proyecto/a.txt");
        }
        otro => panic!("esperaba PeticionNoSoportada, llegó {otro:?}"),
    }

    assert!(matches!(
        decodificar_str("{json roto"),
        Err(ErrorAcp::Json(_))
    ));
}

#[test]
fn decodificar_falla_cerrado_en_mensajes_malformados_e_identificadores_inseguros() {
    let invalidos = [
        // Sin jsonrpc 2.0 o no objeto.
        json!([1, 2, 3]),
        json!({"method": "session/update", "params": {}}),
        json!({"jsonrpc": "1.0", "id": 1, "result": {}}),
        // Respuesta con id nulo, sin result/error, o con ambos.
        json!({"jsonrpc": "2.0", "id": null, "result": {}}),
        json!({"jsonrpc": "2.0", "id": 1}),
        json!({"jsonrpc": "2.0", "id": 1, "result": {}, "error": {"code": -1, "message": "x"}}),
        json!({"jsonrpc": "2.0", "id": 1, "error": {"message": "sin codigo"}}),
        // Permiso sin opciones, con duplicado o sin toolCallId.
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_1",
                "toolCall": {"toolCallId": "call_1"},
                "options": []
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_1",
                "toolCall": {"toolCallId": "call_1"},
                "options": [
                    {"optionId": "dup", "name": "A", "kind": "allow_once"},
                    {"optionId": "dup", "name": "B", "kind": "reject_once"}
                ]
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_1",
                "toolCall": {},
                "options": [{"optionId": "ok", "name": "Ok", "kind": "allow_once"}]
            }
        }),
        // Opciones de permiso sin name o sin kind.
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_1",
                "toolCall": {"toolCallId": "call_1"},
                "options": [{"optionId": "ok", "kind": "allow_once"}]
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_1",
                "toolCall": {"toolCallId": "call_1"},
                "options": [{"optionId": "ok", "name": "Ok"}]
            }
        }),
        // tool_call sin toolCallId.
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "ses_1",
                "update": {"sessionUpdate": "tool_call", "name": "write"}
            }
        }),
    ];
    for caso in invalidos {
        assert!(
            matches!(decodificar_valor(caso.clone()), Err(ErrorAcp::Protocolo(_))),
            "debió fallar cerrado para: {caso}"
        );
    }

    // Identificadores con control, bidi/invisibles o longitud > 256.
    let esc = char::from(27u8);
    let permiso = |id: Value, sid: &str, tool_id: &str, opt_id: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/request_permission",
            "params": {
                "sessionId": sid,
                "toolCall": {"toolCallId": tool_id, "name": "write"},
                "options": [{"optionId": opt_id, "name": "Allow", "kind": "allow_once"}]
            }
        })
    };
    let malos = [
        permiso(json!(format!("id{esc}[2J")), "ses_1", "call_1", "once"),
        permiso(json!("1"), &format!("ses{esc}1"), "call_1", "once"),
        permiso(json!("1"), "ses_1", "call\u{202E}1", "once"),
        permiso(json!("1"), "ses_1", "call_1", "opt\u{200B}1"),
        permiso(json!("r".repeat(257)), "ses_1", "call_1", "once"),
        permiso(json!("1"), "ses_1", &"c".repeat(257), "once"),
    ];
    for caso in malos {
        match decodificar_valor(caso) {
            Err(ErrorAcp::Protocolo(msg)) => {
                assert!(!msg.contains(esc), "el error no debe reflejar secuencias");
                assert!(!msg.contains('\u{202E}'));
                assert!(!msg.contains('\u{200B}'));
            }
            otro => panic!("se esperaba ErrorAcp::Protocolo, llegó {otro:?}"),
        }
    }

    // Decodificadores de respuesta obligan campos críticos.
    assert!(matches!(
        decodificar_respuesta_inicializacion(&json!({})),
        Err(ErrorAcp::Protocolo(_))
    ));
    assert!(matches!(
        decodificar_respuesta_nueva_sesion(&json!({"sessionId": "  "})),
        Err(ErrorAcp::Protocolo(_))
    ));
    assert!(matches!(
        decodificar_respuesta_prompt(&json!({})),
        Err(ErrorAcp::Protocolo(_))
    ));
}

// Fixtures saneados de OpenCode y Antigravity.

#[test]
fn decodificar_fixtures_opencode() {
    let simple = leer_fixture("opencode-simple.log");
    let mensajes: Vec<MensajeRpc> = simple
        .lines()
        .filter_map(|l| l.strip_prefix(">> "))
        .map(|l| decodificar_str(l).expect("decodificar opencode-simple"))
        .collect();

    match &mensajes[0] {
        MensajeRpc::RespuestaOk { id, resultado } => {
            assert_eq!(*id, IdRpc::Numero(1));
            let init = decodificar_respuesta_inicializacion(resultado).expect("init opencode");
            assert_eq!(init.protocol_version, 1);
            assert_eq!(
                init.agente.as_ref().map(|a| a.nombre.as_str()),
                Some("OpenCode")
            );
            assert!(init.capacidades_agente.load_session);
            assert_eq!(init.metodos_auth.len(), 1);
        }
        otro => panic!("esperaba RespuestaOk(1), llegó {otro:?}"),
    }

    match &mensajes[1] {
        MensajeRpc::RespuestaOk { id, resultado } => {
            assert_eq!(*id, IdRpc::Numero(2));
            let ses = decodificar_respuesta_nueva_sesion(resultado).expect("session/new opencode");
            assert_eq!(ses.session_id, "ses_000000000000000000000001");
            assert!(ses.modos.is_none());
            assert!(ses.modelos.is_none());
            assert!(ses.opciones_config.len() >= 2);
        }
        otro => panic!("esperaba RespuestaOk(2), llegó {otro:?}"),
    }

    assert!(mensajes.iter().any(|m| matches!(
        m,
        MensajeRpc::ActualizacionSesion(a)
            if matches!(a.detalle, DetalleActualizacion::ComandosDisponibles(ref c) if c.len() == 2)
    )));
    assert!(mensajes.iter().any(|m| matches!(
        m,
        MensajeRpc::ActualizacionSesion(a)
            if matches!(a.detalle, DetalleActualizacion::InfoSesion(ref i) if i.titulo.is_some())
    )));
    assert!(mensajes.iter().any(|m| matches!(
        m,
        MensajeRpc::ActualizacionSesion(a)
            if matches!(a.detalle, DetalleActualizacion::FragmentoPensamiento { .. })
    )));
    assert!(mensajes.iter().any(|m| matches!(
        m,
        MensajeRpc::ActualizacionSesion(a)
            if matches!(
                a.detalle,
                DetalleActualizacion::FragmentoMensaje {
                    contenido: BloqueContenido::Texto { ref texto },
                    ..
                } if texto == "listo"
            )
    )));
    assert!(mensajes.iter().any(|m| matches!(
        m,
        MensajeRpc::ActualizacionSesion(a)
            if matches!(a.detalle, DetalleActualizacion::Uso(ref u) if u.costo.is_some())
    )));

    match mensajes.last().expect("último") {
        MensajeRpc::RespuestaOk { id, resultado } => {
            assert_eq!(*id, IdRpc::Numero(3));
            let res = decodificar_respuesta_prompt(resultado).expect("prompt opencode");
            assert_eq!(res.stop_reason, RazonParada::EndTurn);
            let uso = res.uso.expect("uso");
            assert_eq!(uso.input_tokens, 8324);
            assert_eq!(uso.output_tokens, 3);
            assert_eq!(uso.thought_tokens, 20);
        }
        otro => panic!("esperaba RespuestaOk(3), llegó {otro:?}"),
    }

    for (nombre, stop_esperado) in [
        ("opencode-allow.log", RazonParada::EndTurn),
        ("opencode-deny.log", RazonParada::Cancelled),
    ] {
        let txt = leer_fixture(nombre);
        let msgs: Vec<MensajeRpc> = txt
            .lines()
            .filter_map(|l| l.strip_prefix(">> "))
            .map(|l| decodificar_str(l).expect("decodificar fixture opencode"))
            .collect();
        assert!(msgs.iter().any(|m| matches!(
            m,
            MensajeRpc::SolicitudPermiso(s)
                if s.id == IdRpc::Numero(0)
                    && s.opciones.iter().any(|o| o.option_id == "once" && o.tipo == TipoOpcionPermiso::AllowOnce)
                    && s.opciones.iter().any(|o| o.option_id == "reject" && o.tipo == TipoOpcionPermiso::RejectOnce)
        )));
        match msgs.last().expect("último") {
            MensajeRpc::RespuestaOk { resultado, .. } => {
                let res = decodificar_respuesta_prompt(resultado).expect("resultado");
                assert_eq!(res.stop_reason, stop_esperado);
            }
            otro => panic!("esperaba RespuestaOk en {nombre}, llegó {otro:?}"),
        }
    }

    let cancel = leer_fixture("opencode-cancel.log");
    let msgs_cancel: Vec<MensajeRpc> = cancel
        .lines()
        .filter_map(|l| l.strip_prefix(">> "))
        .map(|l| decodificar_str(l).expect("decodificar opencode-cancel"))
        .collect();
    match msgs_cancel.last().expect("último") {
        MensajeRpc::RespuestaOk { resultado, .. } => {
            let res = decodificar_respuesta_prompt(resultado).expect("resultado cancel");
            assert_eq!(res.stop_reason, RazonParada::Cancelled);
            assert!(res.uso.is_none());
        }
        otro => panic!("esperaba RespuestaOk en opencode-cancel, llegó {otro:?}"),
    }
}

#[test]
fn decodificar_fixtures_antigravity() {
    let simple = leer_fixture("agy-simple.log");
    let mensajes: Vec<MensajeRpc> = simple
        .lines()
        .filter_map(|l| l.strip_prefix(">> "))
        .map(|l| decodificar_str(l).expect("decodificar agy-simple"))
        .collect();

    match &mensajes[0] {
        MensajeRpc::RespuestaOk { id, resultado } => {
            assert_eq!(*id, IdRpc::Numero(1));
            let init = decodificar_respuesta_inicializacion(resultado).expect("init agy");
            assert_eq!(
                init.agente.as_ref().map(|a| a.nombre.as_str()),
                Some("Antigravity ACP Server")
            );
        }
        otro => panic!("esperaba RespuestaOk(1), llegó {otro:?}"),
    }

    match &mensajes[1] {
        MensajeRpc::RespuestaOk { id, resultado } => {
            assert_eq!(*id, IdRpc::Numero(2));
            let ses = decodificar_respuesta_nueva_sesion(resultado).expect("session/new agy");
            assert_eq!(ses.session_id, "00000000-0000-4000-8000-000000000101");
            assert_eq!(
                ses.modos.as_ref().map(|m| m.modo_actual.as_str()),
                Some("default")
            );
            assert_eq!(
                ses.modelos.as_ref().map(|m| m.modelo_actual.as_str()),
                Some("gemini-4-neon-high")
            );
            assert!(!ses.opciones_config.is_empty());
        }
        otro => panic!("esperaba RespuestaOk(2), llegó {otro:?}"),
    }

    for nombre in ["agy-cmdallow.log", "agy-cmddeny.log"] {
        let txt = leer_fixture(nombre);
        let msgs: Vec<MensajeRpc> = txt
            .lines()
            .filter_map(|l| l.strip_prefix(">> "))
            .map(|l| decodificar_str(l).expect("decodificar fixture agy"))
            .collect();
        // Antigravity envía id de permiso como cadena ("1").
        assert!(msgs.iter().any(|m| matches!(
            m,
            MensajeRpc::SolicitudPermiso(s)
                if s.id == IdRpc::Texto("1".to_string())
                    && s.llamada.nombre.as_deref() == Some("run_command")
                    && s.llamada.tipo.as_deref() == Some("execute")
                    && s.opciones.iter().any(|o| o.option_id == "allow")
                    && s.opciones.iter().any(|o| o.option_id == "deny")
        )));
    }

    // En agy-cmddeny.log `rawOutput` llega como cadena y `status` es `failed`.
    let deny = leer_fixture("agy-cmddeny.log");
    let msgs_deny: Vec<MensajeRpc> = deny
        .lines()
        .filter_map(|l| l.strip_prefix(">> "))
        .map(|l| decodificar_str(l).expect("decodificar agy-cmddeny"))
        .collect();
    assert!(msgs_deny.iter().any(|m| matches!(
        m,
        MensajeRpc::ActualizacionSesion(a)
            if matches!(
                a.detalle,
                DetalleActualizacion::ActualizacionHerramienta(ref t)
                    if t.estado.as_deref() == Some("failed")
                        && t.salida_cruda.as_ref().is_some_and(Value::is_string)
            )
    )));

    let cancel = leer_fixture("agy-cancel.log");
    let msgs_cancel: Vec<MensajeRpc> = cancel
        .lines()
        .filter_map(|l| l.strip_prefix(">> "))
        .map(|l| decodificar_str(l).expect("decodificar agy-cancel"))
        .collect();
    match msgs_cancel.last().expect("último") {
        MensajeRpc::RespuestaOk { resultado, .. } => {
            let res = decodificar_respuesta_prompt(resultado).expect("resultado agy-cancel");
            assert_eq!(res.stop_reason, RazonParada::Cancelled);
        }
        otro => panic!("esperaba RespuestaOk en agy-cancel, llegó {otro:?}"),
    }
}

#[test]
fn fixtures_acp_no_contienen_datos_sensibles() {
    for nombre in [
        "opencode-simple.log",
        "opencode-allow.log",
        "opencode-deny.log",
        "opencode-cancel.log",
        "agy-simple.log",
        "agy-cmdallow.log",
        "agy-cmddeny.log",
        "agy-cancel.log",
        "agy-transporte-continua.log",
        "agy-transporte-continua-falla.log",
        "agy-transporte-continua-error-rpc.log",
        "agy-transporte-sin-modelo.log",
        "agy-transporte-recuperado.log",
        "agy-transporte-interrumpido.log",
    ] {
        let texto = leer_fixture(nombre);
        let minus = texto.to_ascii_lowercase();
        for prohibido in [
            "appdata",
            "c:\\users\\",
            "c:/users/",
            "/home/",
            "/users/",
            "@",
            "scratchpad",
        ] {
            assert!(
                !minus.contains(prohibido),
                "el fixture {nombre} contiene dato sensible prohibido: {prohibido}"
            );
        }
        for linea in texto.lines().filter(|l| !l.trim().is_empty()) {
            let cuerpo = linea
                .strip_prefix("<< ")
                .or_else(|| linea.strip_prefix(">> "))
                .expect("cada línea de fixture debe iniciar con << o >>");
            let v: Value = serde_json::from_str(cuerpo).expect("JSON válido en fixture");
            if v["method"] == "session/new" {
                assert_eq!(v["params"]["cwd"], "C:/proyecto", "cwd saneado en {nombre}");
            }
            if v.pointer("/params/update/sessionUpdate")
                .and_then(Value::as_str)
                == Some("available_commands_update")
            {
                let cmds = v
                    .pointer("/params/update/availableCommands")
                    .and_then(Value::as_array)
                    .expect("availableCommands");
                assert!(
                    cmds.len() <= 3,
                    "availableCommands debe estar recortado en {nombre}"
                );
            }
        }
    }
}

// Ciclo de vida de sesión, handshake y correlación de IDs.

#[tokio::test]
async fn e2e_turno_simple_opencode_y_antigravity() {
    for (agente, fixture, sid_esperado, agente_esperado) in [
        (
            AgenteAcp::OpenCode,
            "opencode-simple.log",
            "ses_000000000000000000000001",
            "OpenCode",
        ),
        (
            AgenteAcp::Antigravity,
            "agy-simple.log",
            "00000000-0000-4000-8000-000000000101",
            "Antigravity ACP Server",
        ),
    ] {
        let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(agente, fixture)))
            .await
            .expect("iniciar");
        assert!(sesion.pid().is_some());
        assert_eq!(sesion.session_id(), sid_esperado);
        assert_eq!(
            sesion
                .inicializacion()
                .agente
                .as_ref()
                .map(|a| a.nombre.as_str()),
            Some(agente_esperado)
        );
        assert_eq!(sesion.info_sesion().session_id, sid_esperado);
        assert!(!sesion.turno_activo());

        let envio = con_limite(sesion.enviar_mensaje("responde solo: listo", ModoEnvio::Seguir))
            .await
            .expect("enviar");
        assert_eq!(envio, EstadoEnvio::Enviado);
        assert!(sesion.turno_activo());

        let mut texto = String::new();
        let mut vio_resultado = false;
        while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoAcp::Actualizacion(a) => {
                    if let DetalleActualizacion::FragmentoMensaje {
                        contenido: BloqueContenido::Texto { texto: t },
                        ..
                    } = a.detalle
                    {
                        texto.push_str(&t);
                    }
                }
                EventoAcp::Resultado(r) => {
                    assert_eq!(r.stop_reason, RazonParada::EndTurn);
                    assert!(r.uso.is_some());
                    vio_resultado = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(vio_resultado, "faltó Resultado en {fixture}");
        assert_eq!(texto, "listo");
        assert!(!sesion.turno_activo());

        let term = con_limite(sesion.cerrar()).await.expect("cerrar");
        assert!(term.exito());

        assert!(matches!(
            sesion.enviar_mensaje("otro", ModoEnvio::Seguir).await,
            Err(ErrorAcp::SesionTerminada)
        ));
    }
}

#[tokio::test]
async fn e2e_linea_cruda_y_notificacion_desconocida_no_rompen_sesion() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "crudo_y_desconocido",
    )))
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
        EventoAcp::LineaCruda(s) if s == "advertencia no json en stdout"
    )));
    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoAcp::Desconocido(v) if v["method"] == "agente/futuro"
    )));
    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoAcp::Desconocido(v)
            if v.pointer("/params/update/sessionUpdate").and_then(Value::as_str)
                == Some("actualizacion_futura")
    )));
    assert!(recibidos.iter().any(|e| matches!(
        e,
        EventoAcp::Resultado(r) if r.stop_reason == RazonParada::EndTurn
    )));
    assert!(matches!(
        sesion.enviar_mensaje("tarde", ModoEnvio::Seguir).await,
        Err(ErrorAcp::SesionTerminada)
    ));
}

#[tokio::test]
async fn e2e_respuesta_id_desconocido_falla_cerrado() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "respuesta_id_desconocido",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("hola", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let res = con_limite(sesion.siguiente_evento()).await;
    assert!(
        matches!(res, Err(ErrorAcp::Protocolo(_))),
        "una respuesta con id desconocido debe fallar cerrado, llegó: {res:?}"
    );
    let _ = con_limite(sesion.cancelar()).await;
}

#[tokio::test]
async fn e2e_error_en_handshake_y_error_de_turno() {
    for paso in ["initialize", "session_new"] {
        let mut cfg = config_prueba(AgenteAcp::OpenCode, "error_handshake");
        cfg.plazo_amable = Some(Duration::from_millis(100));
        cfg.env
            .push((OsString::from("AETHER_PRUEBA_PASO"), OsString::from(paso)));
        let res = con_limite(SesionAcp::iniciar(cfg)).await;
        assert!(
            matches!(res, Err(ErrorAcp::ErrorRpc { codigo: -32000, .. })),
            "error en {paso} debió devolver ErrorRpc(-32000)"
        );
    }

    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::Antigravity,
        "error_turno",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("falla", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("siguiente")
        .expect("evento error turno");
    match ev {
        EventoAcp::ErrorTurno(err) => {
            assert_eq!(err.codigo, -32001);
            assert_eq!(err.mensaje, "fallo de turno");
        }
        otro => panic!("esperaba ErrorTurno, llegó {otro:?}"),
    }
    assert!(!sesion.turno_activo());
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito());
}

// Aprobaciones interactivas y peticiones desconocidas (-32601).

#[tokio::test]
async fn e2e_aprobacion_opencode_allow_y_deny() {
    // Allow con id numérico 0.
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::OpenCode,
        "opencode-allow.log",
    )))
    .await
    .expect("iniciar allow");
    con_limite(sesion.enviar_mensaje("crea allow.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_permiso = false;
    let mut vio_resultado = false;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoAcp::SolicitudPermiso(sol) => {
                assert_eq!(sol.id, IdRpc::Numero(0));
                assert_eq!(sesion.aprobaciones_pendientes(), 1);
                vio_permiso = true;

                // Opción no ofrecida debe rechazarse y conservar la solicitud pendiente.
                let invalida = sesion
                    .responder_aprobacion(
                        &sol.id,
                        DecisionPermiso::Seleccionar {
                            option_id: "inexistente".to_string(),
                        },
                    )
                    .await;
                assert!(matches!(invalida, Err(ErrorAcp::OpcionPermisoInvalida(_))));
                assert_eq!(sesion.aprobaciones_pendientes(), 1);

                con_limite(sesion.responder_aprobacion(
                    &sol.id,
                    DecisionPermiso::Seleccionar {
                        option_id: "once".to_string(),
                    },
                ))
                .await
                .expect("permitir");
                assert_eq!(sesion.aprobaciones_pendientes(), 0);

                // Doble respuesta sobre el mismo id debe rechazarse.
                let doble = sesion
                    .responder_aprobacion(&sol.id, DecisionPermiso::Cancelar)
                    .await;
                assert!(matches!(doble, Err(ErrorAcp::AprobacionDesconocida(_))));
            }
            EventoAcp::Resultado(r) => {
                assert_eq!(r.stop_reason, RazonParada::EndTurn);
                vio_resultado = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_permiso && vio_resultado);
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());

    // Deny en OpenCode devuelve stopReason cancelled.
    let mut sesion_deny = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::OpenCode,
        "opencode-deny.log",
    )))
    .await
    .expect("iniciar deny");
    assert!(matches!(
        sesion_deny
            .responder_aprobacion(&IdRpc::Numero(99), DecisionPermiso::Cancelar)
            .await,
        Err(ErrorAcp::AprobacionDesconocida(_))
    ));
    con_limite(sesion_deny.enviar_mensaje("crea deny.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_fallo_tool = false;
    let mut vio_cancelado = false;
    while let Some(ev) = con_limite(sesion_deny.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAcp::SolicitudPermiso(sol) => {
                con_limite(sesion_deny.responder_aprobacion(
                    &sol.id,
                    DecisionPermiso::Seleccionar {
                        option_id: "reject".to_string(),
                    },
                ))
                .await
                .expect("rechazar");
            }
            EventoAcp::Actualizacion(a) => {
                if let DetalleActualizacion::ActualizacionHerramienta(t) = a.detalle
                    && t.estado.as_deref() == Some("failed")
                {
                    vio_fallo_tool = true;
                }
            }
            EventoAcp::Resultado(r) => {
                assert_eq!(r.stop_reason, RazonParada::Cancelled);
                vio_cancelado = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_fallo_tool && vio_cancelado);
    assert!(
        con_limite(sesion_deny.cerrar())
            .await
            .expect("cerrar")
            .exito()
    );
}

#[tokio::test]
async fn e2e_aprobacion_antigravity_id_texto_allow_y_deny() {
    for (fixture, opcion, estado_tool_esperado) in [
        ("agy-cmdallow.log", "allow", "completed"),
        ("agy-cmddeny.log", "deny", "failed"),
    ] {
        let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
            AgenteAcp::Antigravity,
            fixture,
        )))
        .await
        .expect("iniciar");
        con_limite(sesion.enviar_mensaje("ejecuta comando", ModoEnvio::Seguir))
            .await
            .expect("enviar");

        let mut vio_permiso = false;
        let mut vio_estado = false;
        let mut vio_resultado = false;
        while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoAcp::SolicitudPermiso(sol) => {
                    assert_eq!(sol.id, IdRpc::Texto("1".to_string()));
                    vio_permiso = true;
                    con_limite(sesion.responder_aprobacion(
                        &sol.id,
                        DecisionPermiso::Seleccionar {
                            option_id: opcion.to_string(),
                        },
                    ))
                    .await
                    .expect("responder permiso");
                }
                EventoAcp::Actualizacion(a) => {
                    if let DetalleActualizacion::ActualizacionHerramienta(t) = a.detalle
                        && t.estado.as_deref() == Some(estado_tool_esperado)
                    {
                        vio_estado = true;
                    }
                }
                EventoAcp::Resultado(r) => {
                    assert_eq!(r.stop_reason, RazonParada::EndTurn);
                    vio_resultado = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(vio_permiso && vio_estado && vio_resultado);
        assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
    }
}

#[tokio::test]
async fn e2e_peticion_agente_desconocida_responde_32601() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "peticion_desconocida",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("prueba rpc", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut rechazadas = Vec::new();
    let mut texto = String::new();
    let mut vio_fin = false;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoAcp::PeticionNoSoportada { id, metodo, .. } => {
                rechazadas.push((id, metodo));
            }
            EventoAcp::Actualizacion(a) => {
                if let DetalleActualizacion::FragmentoMensaje {
                    contenido: BloqueContenido::Texto { texto: t },
                    ..
                } = a.detalle
                {
                    texto.push_str(&t);
                }
            }
            EventoAcp::Resultado(r) => {
                assert_eq!(r.stop_reason, RazonParada::EndTurn);
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }

    assert_eq!(
        rechazadas,
        vec![
            (IdRpc::Numero(77), "fs/read_text_file".to_string()),
            (
                IdRpc::Texto("term-1".to_string()),
                "terminal/create".to_string()
            ),
        ]
    );
    assert_eq!(texto, "rechazadas-ok");
    assert!(vio_fin);
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_limite_aprobaciones_pendientes_y_entrada_enorme() {
    // Parte 1: límite de aprobaciones pendientes (64).
    let mut cfg = config_prueba(AgenteAcp::OpenCode, "tormenta_aprobaciones");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_CANTIDAD"),
        OsString::from((MAX_APROBACIONES_PENDIENTES + 5).to_string()),
    ));
    let mut sesion = con_limite(SesionAcp::iniciar(cfg)).await.expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    for _ in 0..MAX_APROBACIONES_PENDIENTES {
        let ev = con_limite(sesion.siguiente_evento())
            .await
            .expect("dentro del límite");
        assert!(matches!(ev, Some(EventoAcp::SolicitudPermiso(_))));
    }
    assert_eq!(
        sesion.aprobaciones_pendientes(),
        MAX_APROBACIONES_PENDIENTES
    );

    let excedido = con_limite(sesion.siguiente_evento()).await;
    assert!(matches!(
        excedido,
        Err(ErrorAcp::DemasiadasAprobaciones {
            maximo: MAX_APROBACIONES_PENDIENTES
        })
    ));
    let _ = con_limite(sesion.cancelar()).await.expect("cancelar");

    // Parte 2: aprobación con entrada > 1 MiB se cancela de inmediato sin retenerse.
    let mut sesion_enorme = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::Antigravity,
        "aprobacion_enorme",
    )))
    .await
    .expect("iniciar enorme");
    con_limite(sesion_enorme.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vista = false;
    let mut resultado_texto = String::new();
    while let Some(ev) = con_limite(sesion_enorme.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAcp::SolicitudPermiso(_) => {
                panic!("la solicitud enorme no debe quedar pendiente")
            }
            EventoAcp::SolicitudPermisoRechazada { solicitud, motivo } => {
                vista = true;
                assert_eq!(solicitud.id, IdRpc::Texto("perm-enorme".to_string()));
                assert!(motivo.contains("demasiado grande"), "{motivo}");
                assert_eq!(sesion_enorme.aprobaciones_pendientes(), 0);
            }
            EventoAcp::Actualizacion(a) => {
                if let DetalleActualizacion::FragmentoMensaje {
                    contenido: BloqueContenido::Texto { texto },
                    ..
                } = a.detalle
                {
                    resultado_texto.push_str(&texto);
                }
            }
            EventoAcp::Resultado(_) => break,
            _ => {}
        }
    }
    assert!(vista);
    assert_eq!(resultado_texto, "cancelled");
    assert!(matches!(
        sesion_enorme
            .responder_aprobacion(
                &IdRpc::Texto("perm-enorme".to_string()),
                DecisionPermiso::Cancelar
            )
            .await,
        Err(ErrorAcp::AprobacionDesconocida(_))
    ));
    let _ = con_limite(sesion_enorme.cerrar()).await;
}

// Interrupción de turno (session/cancel) frente a cancelación del árbol de procesos.

#[tokio::test]
async fn e2e_interrumpir_turno_opencode_y_antigravity() {
    for (agente, fixture) in [
        (AgenteAcp::OpenCode, "opencode-cancel.log"),
        (AgenteAcp::Antigravity, "agy-cancel.log"),
    ] {
        let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(agente, fixture)))
            .await
            .expect("iniciar");

        assert!(matches!(
            sesion.interrumpir_turno().await,
            Err(ErrorAcp::SinTurnoActivo)
        ));

        con_limite(sesion.enviar_mensaje("escribe un poema largo", ModoEnvio::Seguir))
            .await
            .expect("enviar");

        let mut cancelado_enviado = false;
        let mut vio_cancelled = false;
        while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoAcp::Actualizacion(_) if !cancelado_enviado => {
                    let encolado =
                        con_limite(sesion.enviar_mensaje("no correr", ModoEnvio::Seguir))
                            .await
                            .expect("encolar");
                    assert_eq!(encolado, EstadoEnvio::Encolado { posicion: 1 });
                    assert_eq!(sesion.pendientes_seguimiento(), 1);

                    con_limite(sesion.interrumpir_turno())
                        .await
                        .expect("interrumpir");
                    assert_eq!(sesion.pendientes_seguimiento(), 0);
                    cancelado_enviado = true;
                }
                EventoAcp::Resultado(r) => {
                    assert_eq!(r.stop_reason, RazonParada::Cancelled);
                    vio_cancelled = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(cancelado_enviado && vio_cancelled);
        assert!(!sesion.turno_activo());
        assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
    }
}

#[tokio::test]
async fn e2e_interrumpir_turno_cancela_permisos_pendientes() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::Antigravity,
        "cancelar_con_permiso_pendiente",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("ejecuta acciones", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    // Recibe las dos solicitudes de permiso pendientes (id numérico 0 y texto "perm-2").
    for esperado in [IdRpc::Numero(0), IdRpc::Texto("perm-2".to_string())] {
        let ev = con_limite(sesion.siguiente_evento())
            .await
            .expect("evento")
            .expect("solicitud");
        match ev {
            EventoAcp::SolicitudPermiso(s) => assert_eq!(s.id, esperado),
            otro => panic!("esperaba SolicitudPermiso, llegó {otro:?}"),
        }
    }
    assert_eq!(sesion.aprobaciones_pendientes(), 2);

    // Interrumpir el turno envía session/cancel y responde cancelled a ambos permisos.
    con_limite(sesion.interrumpir_turno())
        .await
        .expect("interrumpir");
    assert_eq!(sesion.aprobaciones_pendientes(), 0);

    let fin = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento fin")
        .expect("resultado");
    assert!(matches!(
        fin,
        EventoAcp::Resultado(r) if r.stop_reason == RazonParada::Cancelled
    ));
    assert!(!sesion.turno_activo());
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_cancelar_proceso_terco_mata_el_arbol() {
    let mut cfg = config_prueba(AgenteAcp::OpenCode, "terco");
    cfg.plazo_amable = Some(Duration::from_millis(250));

    let mut sesion = con_limite(SesionAcp::iniciar(cfg)).await.expect("iniciar");
    con_limite(sesion.enviar_mensaje("trabaja", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("fragmento")
        .expect("evento");
    assert!(matches!(ev, EventoAcp::Actualizacion(_)));

    let inicio = Instant::now();
    let term = con_limite(sesion.cancelar()).await.expect("cancelar");
    assert!(term.forzada);
    assert!(!term.exito());
    assert!(inicio.elapsed() >= Duration::from_millis(200));
    assert!(inicio.elapsed() < Duration::from_secs(5));
    assert!(!sesion.turno_activo());
    assert!(matches!(
        sesion.enviar_mensaje("despues", ModoEnvio::Seguir).await,
        Err(ErrorAcp::SesionTerminada)
    ));
}

// Capacidades, steering y cola de seguimiento acotada.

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
            reanudar_sesion: false,
        }
    );

    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::OpenCode,
        "opencode-simple.log",
    )))
    .await
    .expect("iniciar");
    let res = sesion
        .enviar_mensaje("intervenir", ModoEnvio::Dirigir)
        .await;
    assert!(matches!(
        res,
        Err(ErrorAcp::CapacidadNoSoportada("steering"))
    ));
    let _ = con_limite(sesion.cancelar()).await.expect("cancelar");
}

#[tokio::test]
async fn e2e_followup_encolado_despacho_limite_y_fallo_escritura() {
    // Parte 1: cola llena al superar MAX_COLA_SEGUIMIENTO durante un turno activo.
    let mut cfg_limite = config_prueba(AgenteAcp::OpenCode, "terco");
    cfg_limite.plazo_amable = Some(Duration::from_millis(100));
    let mut sesion_limite = con_limite(SesionAcp::iniciar(cfg_limite))
        .await
        .expect("iniciar");
    con_limite(sesion_limite.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar primero");
    let _ = con_limite(sesion_limite.siguiente_evento())
        .await
        .expect("fragmento");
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
        Err(ErrorAcp::ColaLlena {
            maximo: MAX_COLA_SEGUIMIENTO
        })
    ));
    let _ = con_limite(sesion_limite.cancelar()).await;

    // Parte 2: despacho automático solo después del resultado del turno 1.
    let mut cfg = config_reproducir(AgenteAcp::OpenCode, "opencode-allow.log");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_SEGUIMIENTO"),
        OsString::from("1"),
    ));
    let mut sesion = con_limite(SesionAcp::iniciar(cfg)).await.expect("iniciar");
    assert_eq!(
        con_limite(sesion.enviar_mensaje("primer turno", ModoEnvio::Seguir))
            .await
            .expect("turno 1"),
        EstadoEnvio::Enviado
    );

    let mut resultados = Vec::new();
    let mut texto_turno_2 = String::new();
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoAcp::SolicitudPermiso(sol) => {
                let encolado =
                    con_limite(sesion.enviar_mensaje("segundo turno", ModoEnvio::Seguir))
                        .await
                        .expect("encolar seguimiento");
                assert_eq!(encolado, EstadoEnvio::Encolado { posicion: 1 });
                assert_eq!(sesion.pendientes_seguimiento(), 1);

                con_limite(sesion.responder_aprobacion(
                    &sol.id,
                    DecisionPermiso::Seleccionar {
                        option_id: "once".to_string(),
                    },
                ))
                .await
                .expect("permitir");
            }
            EventoAcp::Actualizacion(a) if resultados.len() == 1 => {
                if let DetalleActualizacion::FragmentoMensaje {
                    contenido: BloqueContenido::Texto { texto },
                    ..
                } = a.detalle
                {
                    texto_turno_2.push_str(&texto);
                }
            }
            EventoAcp::Resultado(r) => {
                resultados.push(r);
                if resultados.len() == 1 {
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
    assert_eq!(resultados[0].stop_reason, RazonParada::EndTurn);
    assert_eq!(resultados[1].stop_reason, RazonParada::EndTurn);
    assert_eq!(texto_turno_2, "seguimiento: segundo turno");
    assert!(!sesion.turno_activo());
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());

    // Parte 3: si falla la escritura al despachar seguimiento tras el resultado,
    // el resultado se entrega igualmente, la cola se conserva y el error se reporta
    // una vez (y cancelar() lo descarta).
    let mut sesion_io = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "result_y_salir",
    )))
    .await
    .expect("iniciar result_y_salir");
    con_limite(sesion_io.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    assert_eq!(
        con_limite(sesion_io.enviar_mensaje("segundo", ModoEnvio::Seguir))
            .await
            .expect("encolar"),
        EstadoEnvio::Encolado { posicion: 1 }
    );
    esperar_terminacion(&sesion_io).await;

    let ev = con_limite(sesion_io.siguiente_evento())
        .await
        .expect("el resultado debe llegar al llamador");
    assert!(matches!(ev, Some(EventoAcp::Resultado(_))));
    assert_eq!(sesion_io.pendientes_seguimiento(), 1);
    assert!(!sesion_io.turno_activo());
    assert!(matches!(
        con_limite(sesion_io.siguiente_evento()).await,
        Err(ErrorAcp::Io(_))
    ));
    let _ = con_limite(sesion_io.cancelar()).await;

    let mut sesion_desc = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "result_y_salir",
    )))
    .await
    .expect("iniciar descarte");
    con_limite(sesion_desc.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    con_limite(sesion_desc.enviar_mensaje("segundo", ModoEnvio::Seguir))
        .await
        .expect("encolar");
    esperar_terminacion(&sesion_desc).await;
    assert!(matches!(
        con_limite(sesion_desc.siguiente_evento())
            .await
            .expect("resultado"),
        Some(EventoAcp::Resultado(_))
    ));
    let _ = con_limite(sesion_desc.cancelar()).await;
    assert!(matches!(
        con_limite(sesion_desc.siguiente_evento()).await,
        Ok(None)
    ));
}

// Endurecimiento: turnos fallidos, permisos fuera de contexto, handshake y etiquetas.

#[tokio::test]
async fn e2e_turno_fallido_vacia_la_cola_de_seguimiento() {
    for modo in ["error_turno", "resultado_invalido"] {
        let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(AgenteAcp::OpenCode, modo)))
            .await
            .expect("iniciar");
        con_limite(sesion.enviar_mensaje("primero", ModoEnvio::Seguir))
            .await
            .expect("enviar");
        con_limite(sesion.enviar_mensaje("obsoleto", ModoEnvio::Seguir))
            .await
            .expect("encolar");
        assert_eq!(sesion.pendientes_seguimiento(), 1);

        let res = con_limite(sesion.siguiente_evento()).await;
        match modo {
            "error_turno" => assert!(matches!(res, Ok(Some(EventoAcp::ErrorTurno(_))))),
            _ => assert!(matches!(res, Err(ErrorAcp::Protocolo(_)))),
        }
        assert!(!sesion.turno_activo());
        assert_eq!(sesion.pendientes_seguimiento(), 0, "modo {modo}");

        // Un turno posterior no arrastra el mensaje viejo.
        let est = con_limite(sesion.enviar_mensaje("nuevo", ModoEnvio::Seguir))
            .await
            .expect("nuevo turno");
        assert_eq!(est, EstadoEnvio::Enviado);
        assert_eq!(sesion.pendientes_seguimiento(), 0);
        let _ = con_limite(sesion.cancelar()).await;
    }
}

#[tokio::test]
async fn e2e_permisos_fuera_de_turno_o_de_otra_sesion_se_cancelan() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::Antigravity,
        "permiso_invalido",
    )))
    .await
    .expect("iniciar");

    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("permiso fuera de turno");
    assert!(
        matches!(&ev, EventoAcp::SolicitudPermisoRechazada { motivo, .. } if motivo.contains("fuera de turno")),
        "llegó: {ev:?}"
    );
    assert_eq!(sesion.aprobaciones_pendientes(), 0);

    con_limite(sesion.enviar_mensaje("hola", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("permiso de otra sesión");
    assert!(
        matches!(&ev, EventoAcp::SolicitudPermisoRechazada { motivo, .. } if motivo.contains("otra sesión")),
        "llegó: {ev:?}"
    );
    assert_eq!(sesion.aprobaciones_pendientes(), 0);

    let fin = con_limite(sesion.siguiente_evento())
        .await
        .expect("evento")
        .expect("resultado");
    assert!(matches!(fin, EventoAcp::Resultado(_)));
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_handshake_version_distinta_y_bytes_excesivos_fallan_cerrado() {
    let mut cfg = config_prueba(AgenteAcp::OpenCode, "version_distinta");
    cfg.plazo_amable = Some(Duration::from_millis(200));
    let res = con_limite(SesionAcp::iniciar(cfg)).await;
    assert!(matches!(res, Err(ErrorAcp::Protocolo(_))));

    let mut cfg = config_prueba(AgenteAcp::OpenCode, "handshake_enorme");
    cfg.plazo_amable = Some(Duration::from_millis(200));
    let res = con_limite(SesionAcp::iniciar(cfg)).await;
    assert!(matches!(res, Err(ErrorAcp::Protocolo(_))));
}

#[test]
fn decodificar_sanea_etiquetas_del_agente() {
    let esc = char::from(27u8);
    let largo = "é".repeat(5000);
    let msg = json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "session/request_permission",
        "params": {
            "sessionId": "ses_1",
            "toolCall": {
                "toolCallId": "call_1",
                "title": format!("a\u{202E}b{esc}[2Jc"),
                "kind": format!("ed{esc}it"),
                "status": largo
            },
            "options": [
                {"optionId": "once", "name": format!("Allow\u{202E}{esc}"), "kind": "allow_once"},
                {"optionId": "raro", "name": "Raro", "kind": "allow\u{202E}_once"}
            ]
        }
    });
    match decodificar_valor(msg).expect("permiso") {
        MensajeRpc::SolicitudPermiso(s) => {
            let titulo = s.llamada.titulo.expect("titulo");
            assert_eq!(titulo, "a\u{FFFD}b\u{FFFD}[2Jc");
            assert_eq!(s.llamada.tipo.as_deref(), Some("ed\u{FFFD}it"));
            let estado = s.llamada.estado.expect("estado");
            assert!(estado.len() <= 1024 && !estado.is_empty());
            assert_eq!(s.opciones[0].nombre, "Allow\u{FFFD}\u{FFFD}");
            assert_eq!(
                s.opciones[1].tipo,
                TipoOpcionPermiso::Otro("allow\u{FFFD}_once".to_owned())
            );
        }
        otro => panic!("esperaba SolicitudPermiso, llegó {otro:?}"),
    }
}

#[test]
fn decodificar_sanea_rutas_y_titulo_de_sesion_y_rechaza_caracteres_de_etiqueta() {
    let esc = char::from(27u8);
    let larga = "a".repeat(10_000);
    let msg = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "ses_1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call_1",
                "title": "t\u{E0041}x",
                "locations": [
                    {"path": format!("C:/p{esc}[2J\u{202E}x")},
                    {"path": larga}
                ]
            }
        }
    });
    match decodificar_valor(msg).expect("tool_call") {
        MensajeRpc::ActualizacionSesion(a) => match a.detalle {
            DetalleActualizacion::LlamadaHerramienta(l) => {
                assert_eq!(l.titulo.as_deref(), Some("t\u{FFFD}x"));
                assert_eq!(l.ubicaciones[0].ruta, "C:/p\u{FFFD}[2J\u{FFFD}x");
                assert_eq!(l.ubicaciones[1].ruta.len(), 4096);
            }
            otro => panic!("esperaba LlamadaHerramienta, llegó {otro:?}"),
        },
        otro => panic!("esperaba ActualizacionSesion, llegó {otro:?}"),
    }

    let info = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "ses_1",
            "update": {"sessionUpdate": "session_info_update", "title": format!("a{esc}b\u{202E}")}
        }
    });
    match decodificar_valor(info).expect("info") {
        MensajeRpc::ActualizacionSesion(a) => match a.detalle {
            DetalleActualizacion::InfoSesion(i) => {
                assert_eq!(i.titulo.as_deref(), Some("a\u{FFFD}b\u{FFFD}"));
            }
            otro => panic!("esperaba InfoSesion, llegó {otro:?}"),
        },
        otro => panic!("esperaba ActualizacionSesion, llegó {otro:?}"),
    }

    let id_malo = json!({
        "jsonrpc": "2.0",
        "id": "r\u{E0041}1",
        "method": "fs/read_text_file",
        "params": {}
    });
    assert!(matches!(
        decodificar_valor(id_malo),
        Err(ErrorAcp::Protocolo(_))
    ));
}

#[test]
fn opciones_config_agrupadas_se_aplanan() {
    let info = decodificar_respuesta_nueva_sesion(&json!({
        "sessionId": "ses_1",
        "configOptions": [{
            "id": "model",
            "name": "Model",
            "type": "select",
            "currentValue": "model-1",
            "options": [
                {"value": "model-0", "name": "Modelo 0"},
                {"group": "g", "name": "Grupo", "options": [
                    {"value": "model-1", "name": "Modelo 1"},
                    {"value": "model-2", "name": "Modelo 2", "description": "d"}
                ]}
            ]
        }]
    }))
    .expect("session/new");
    let valores: Vec<&str> = info.opciones_config[0]
        .opciones
        .iter()
        .map(|o| o.valor.as_str())
        .collect();
    assert_eq!(valores, ["model-0", "model-1", "model-2"]);
    assert_eq!(
        info.opciones_config[0].valor_actual.as_deref(),
        Some("model-1")
    );
}

#[tokio::test]
async fn handshake_sin_respuesta_vence_el_plazo() {
    let mut cfg = config_prueba(AgenteAcp::OpenCode, "silencio_handshake");
    cfg.plazo_handshake = Duration::from_millis(300);
    let inicio = Instant::now();
    let res = con_limite(SesionAcp::iniciar(cfg)).await;
    assert!(
        matches!(&res, Err(ErrorAcp::PlazoAgotado { metodo }) if metodo == "initialize"),
        "llegó: {:?}",
        res.err()
    );
    assert!(inicio.elapsed() < Duration::from_secs(15));
}

#[tokio::test]
async fn respuesta_ilegible_a_un_prompt_cierra_el_turno() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "respuesta_ambigua",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    con_limite(sesion.enviar_mensaje("seguimiento", ModoEnvio::Seguir))
        .await
        .expect("encolar");
    let res = con_limite(sesion.siguiente_evento()).await;
    assert!(matches!(res, Err(ErrorAcp::Protocolo(_))), "llegó: {res:?}");
    assert!(!sesion.turno_activo());
    assert_eq!(sesion.pendientes_seguimiento(), 0);
    let _ = con_limite(sesion.cancelar()).await;
}

#[tokio::test]
async fn solicitud_invalida_se_cancela_aun_con_el_limite_de_pendientes_lleno() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "tormenta_y_otra_sesion",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    for _ in 0..MAX_APROBACIONES_PENDIENTES {
        let ev = con_limite(sesion.siguiente_evento()).await.expect("evento");
        assert!(matches!(ev, Some(EventoAcp::SolicitudPermiso(_))));
    }
    let ev = con_limite(sesion.siguiente_evento()).await.expect("evento");
    assert!(
        matches!(ev, Some(EventoAcp::SolicitudPermisoRechazada { .. })),
        "llegó: {ev:?}"
    );
    assert_eq!(
        sesion.aprobaciones_pendientes(),
        MAX_APROBACIONES_PENDIENTES
    );
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito(), "el agente no recibió cancelled: {term:?}");
}

#[tokio::test]
async fn seguimiento_retenido_precede_a_un_mensaje_nuevo() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "result_y_salir",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("primero", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    con_limite(sesion.enviar_mensaje("segundo", ModoEnvio::Seguir))
        .await
        .expect("encolar");
    esperar_terminacion(&sesion).await;
    let ev = con_limite(sesion.siguiente_evento()).await;
    assert!(matches!(ev, Ok(Some(EventoAcp::Resultado(_)))));
    assert_eq!(sesion.pendientes_seguimiento(), 1);
    assert!(matches!(
        con_limite(sesion.siguiente_evento()).await,
        Err(ErrorAcp::Io(_))
    ));

    // Con el proceso caído el despacho del retenido falla: el error se propaga
    // y ni la cola ni el estado cambian.
    let est = con_limite(sesion.enviar_mensaje("tercero", ModoEnvio::Seguir)).await;
    assert!(matches!(est, Err(ErrorAcp::Io(_))), "{est:?}");
    assert_eq!(sesion.pendientes_seguimiento(), 1);
    assert!(!sesion.turno_activo());
    let _ = con_limite(sesion.cancelar()).await;
}

#[tokio::test]
async fn reproduccion_falla_si_el_cliente_envia_mensajes_de_mas() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::OpenCode,
        "opencode-simple.log",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("responde solo: listo", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        if matches!(ev, EventoAcp::Resultado(_)) {
            break;
        }
    }
    con_limite(sesion.enviar_mensaje("de mas", ModoEnvio::Seguir))
        .await
        .expect("enviar de mas");
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(!term.exito(), "la reproducción debía fallar: {term:?}");
}

#[test]
fn bytes_llamada_mide_el_toolcall_serializado() {
    let ubicaciones: Vec<Value> = (0..50_000)
        .map(|_| json!({"path": "/x", "line": 100}))
        .collect();
    let linea = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "session/request_permission",
        "params": {
            "sessionId": "ses_1",
            "toolCall": {"toolCallId": "call_1", "locations": ubicaciones},
            "options": [{"optionId": "ok", "name": "Ok", "kind": "allow_once"}]
        }
    });
    match decodificar_valor(linea).expect("decodificar") {
        MensajeRpc::SolicitudPermiso(sol) => assert!(sol.bytes_llamada > 1024 * 1024),
        otro => panic!("se esperaba SolicitudPermiso, llegó {otro:?}"),
    }
}

#[tokio::test]
async fn solicitud_valida_sobre_el_limite_se_cancela_antes_de_fallar() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "tormenta_excedida",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    for _ in 0..MAX_APROBACIONES_PENDIENTES {
        let ev = con_limite(sesion.siguiente_evento()).await.expect("evento");
        assert!(matches!(ev, Some(EventoAcp::SolicitudPermiso(_))));
    }
    let res = con_limite(sesion.siguiente_evento()).await;
    assert!(matches!(res, Err(ErrorAcp::DemasiadasAprobaciones { .. })));
    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito(), "el agente no recibió cancelled: {term:?}");
}

#[test]
fn textos_del_agente_se_sanean_al_decodificar() {
    let sucio = "x\u{202E}y\u{0007}z";
    let limpio = "x\u{FFFD}y\u{FFFD}z";
    let info = decodificar_respuesta_nueva_sesion(&json!({
        "sessionId": "ses_1",
        "modes": {"currentModeId": "m", "availableModes": [
            {"id": "m", "name": sucio, "description": sucio},
            {"id": "m\u{202E}", "name": "invalido"}
        ]},
        "models": {"currentModelId": "a", "availableModels": [
            {"modelId": "a", "name": sucio, "description": sucio}
        ]},
        "configOptions": [{
            "id": "o", "name": sucio, "description": sucio, "type": "select",
            "currentValue": "v",
            "options": [
                {"value": "v", "name": sucio, "description": sucio},
                {"value": "v\u{202E}", "name": "invalido"},
                {"group": "g", "name": sucio, "options": [
                    {"value": "w", "name": sucio, "description": sucio}
                ]}
            ]
        }]
    }))
    .expect("session/new");
    let modos = info.modos.expect("modos");
    assert_eq!(modos.disponibles.len(), 1);
    assert_eq!(modos.disponibles[0].nombre, limpio);
    assert_eq!(modos.disponibles[0].descripcion.as_deref(), Some(limpio));
    let modelo = &info.modelos.expect("modelos").disponibles[0];
    assert_eq!(modelo.nombre, limpio);
    assert_eq!(modelo.descripcion.as_deref(), Some(limpio));
    let opcion = &info.opciones_config[0];
    assert_eq!(opcion.nombre, limpio);
    assert_eq!(opcion.opciones.len(), 2);
    assert_eq!(opcion.valor_actual.as_deref(), Some("v"));
    for v in &opcion.opciones {
        assert_eq!(v.nombre, limpio);
        assert_eq!(v.descripcion.as_deref(), Some(limpio));
    }

    let init = decodificar_respuesta_inicializacion(&json!({
        "protocolVersion": 1,
        "authMethods": [
            {"id": "a", "name": sucio, "description": sucio},
            {"id": "a\u{0007}", "name": "invalido"}
        ],
        "agentInfo": {"name": sucio, "version": sucio}
    }))
    .expect("initialize");
    assert_eq!(init.metodos_auth.len(), 1);
    assert_eq!(init.metodos_auth[0].nombre, limpio);
    assert_eq!(init.agente.expect("agente").nombre, limpio);
}

#[test]
fn etiquetas_y_selectores_de_variacion_se_reemplazan_o_rechazan() {
    for c in [
        '\u{E0000}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{E0100}',
        '\u{E01EF}',
    ] {
        let info = decodificar_respuesta_nueva_sesion(&json!({
            "sessionId": "ses_1",
            "modes": {"currentModeId": "m", "availableModes": [
                {"id": "m", "name": format!("a{c}b")},
                {"id": format!("m{c}"), "name": "invalido"}
            ]}
        }))
        .expect("session/new");
        let modos = info.modos.expect("modos");
        assert_eq!(
            modos.disponibles.len(),
            1,
            "id con U+{:04X} debía rechazarse",
            c as u32
        );
        assert_eq!(modos.disponibles[0].nombre, "a\u{FFFD}b");

        let id_malo = json!({
            "jsonrpc": "2.0",
            "id": format!("r{c}1"),
            "method": "fs/read_text_file",
            "params": {}
        });
        assert!(
            matches!(decodificar_valor(id_malo), Err(ErrorAcp::Protocolo(_))),
            "id con U+{:04X} debía rechazarse",
            c as u32
        );
    }
}

#[test]
fn current_value_con_caracteres_invisibles_o_de_control_se_descarta() {
    for malo in ["v\u{202E}", "v\u{0007}", "v\u{200B}", "\u{001B}[31mv"] {
        let info = decodificar_respuesta_nueva_sesion(&json!({
            "sessionId": "ses_1",
            "configOptions": [{
                "id": "o", "name": "O", "type": "select",
                "currentValue": malo,
                "options": [{"value": "v", "name": "V"}]
            }]
        }))
        .expect("session/new");
        assert_eq!(
            info.opciones_config[0].valor_actual, None,
            "currentValue {malo:?} debía descartarse"
        );
    }
}

#[tokio::test]
async fn exceso_de_aprobaciones_se_reporta_aunque_falle_la_respuesta_cancelled() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "tormenta_excedida_y_salir",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("inicia", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    for _ in 0..MAX_APROBACIONES_PENDIENTES {
        let ev = con_limite(sesion.siguiente_evento()).await.expect("evento");
        assert!(matches!(ev, Some(EventoAcp::SolicitudPermiso(_))));
    }
    // El agente ya salió: escribir la respuesta `cancelled` falla, pero el error
    // reportado debe seguir siendo el exceso de aprobaciones.
    esperar_terminacion(&sesion).await;
    let res = con_limite(sesion.siguiente_evento()).await;
    assert!(
        matches!(res, Err(ErrorAcp::DemasiadasAprobaciones { .. })),
        "llegó: {res:?}"
    );
}

#[tokio::test]
async fn stderr_reciente_se_sanea() {
    let sesion = con_limite(SesionAcp::iniciar(config_prueba(
        AgenteAcp::OpenCode,
        "stderr_sucio",
    )))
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

#[test]
fn mensaje_de_error_rpc_se_sanea() {
    let msg = decodificar_valor(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "error": {"code": -32000, "message": "mal\u{202E}\u{001B}[31m"}
    }))
    .expect("decodificar");
    match msg {
        MensajeRpc::RespuestaError { error, .. } => {
            assert_eq!(error.mensaje, "mal\u{FFFD}\u{FFFD}[31m");
        }
        otro => panic!("se esperaba RespuestaError, llegó {otro:?}"),
    }
}

// Tope opcional del heap de V8 mediante NODE_OPTIONS.

#[test]
fn max_old_space_mb_cero_se_rechaza() {
    let mut cfg = ConfigAcp::opencode();
    cfg.max_old_space_mb = Some(0);
    assert!(matches!(
        construir_spec(&cfg),
        Err(ErrorAcp::ConfiguracionInvalida(_))
    ));
}

/// Lanza `acp_prueba` en modo `eco_env` y devuelve el `NODE_OPTIONS` que recibió el hijo.
async fn node_options_recibido_acp(
    max_old_space_mb: Option<u32>,
    previo: Option<(&str, &str)>,
) -> Value {
    let mut cfg = config_prueba(AgenteAcp::OpenCode, "eco_env");
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_VARS"),
        OsString::from("NODE_OPTIONS"),
    ));
    if let Some((clave, valor)) = previo {
        cfg.env.push((OsString::from(clave), OsString::from(valor)));
    }
    cfg.max_old_space_mb = max_old_space_mb;
    let mut sesion = con_limite(SesionAcp::iniciar(cfg))
        .await
        .expect("iniciar sesión");
    let ev = con_limite(sesion.siguiente_evento())
        .await
        .expect("decodificar")
        .expect("evento eco_env");
    let valor = match ev {
        EventoAcp::Desconocido(v) => {
            assert_eq!(v["method"], "prueba/env");
            v["params"]["vars"]["NODE_OPTIONS"].clone()
        }
        otro => panic!("se esperaba Desconocido(prueba/env), llegó {otro:?}"),
    };
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");
    valor
}

#[tokio::test]
async fn e2e_acp_node_options_opcional_y_preserva_valor_existente() {
    assert_eq!(node_options_recibido_acp(None, None).await, Value::Null);
    assert_eq!(
        node_options_recibido_acp(Some(aether_proveedores::MAX_OLD_SPACE_MB_RECOMENDADO), None)
            .await,
        json!("--max-old-space-size=2048")
    );
    assert_eq!(
        node_options_recibido_acp(Some(2048), Some(("NODE_OPTIONS", "--enable-source-maps"))).await,
        json!("--enable-source-maps --max-old-space-size=2048")
    );
}

// Errores de transporte de Antigravity (corte de red sin estado HTTP).

const ERROR_BANNER_RED: &str = "There was a network issue connecting to the server, please try again.\nagent executor error: generating and executing: request failed: Post \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse\": EOF";
const ERROR_POST_EOF: &str = "API error (attempt 1): request failed: Post \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse\": EOF";
const ERROR_LECTURA_EOF: &str = "API error (attempt 1): stream reading error: unexpected EOF";
const ERROR_IDLE: &str =
    "API error (attempt 1): request failed: stream idle timeout (5m0s): context deadline exceeded";

#[test]
fn clasifica_errores_de_transporte_de_antigravity() {
    for texto in [
        ERROR_BANNER_RED,
        ERROR_POST_EOF,
        ERROR_LECTURA_EOF,
        "stream reading error: unexpected EOF",
        "API error (attempt 2): request failed: Get \"https://ejemplo.invalid/v1\": read tcp: connection reset by peer",
        "API error (attempt 1): request failed: Post \"https://ejemplo.invalid/v1\": dial tcp: lookup ejemplo.invalid: no such host",
        "  There was a network issue connecting to the server, please try again.  ",
    ] {
        assert_eq!(
            clasificar_error_transporte(texto),
            Some(TipoErrorTransporte::Red),
            "debió clasificarse como red: {texto:?}"
        );
    }
    for texto in [
        ERROR_IDLE,
        "request failed: stream idle timeout (5m0s): context deadline exceeded",
    ] {
        assert_eq!(
            clasificar_error_transporte(texto),
            Some(TipoErrorTransporte::TiempoAgotado),
            "debió clasificarse como tiempo agotado: {texto:?}"
        );
    }
}

#[test]
fn no_clasifica_como_transporte_respuestas_normales_ni_errores_http() {
    for texto in [
        "",
        "listo",
        // El modelo cita el error dentro de una respuesta normal.
        "El log muestra `stream reading error: unexpected EOF`; revisa la conexión.",
        "Para depurar: There was a network issue connecting to the server, please try again.",
        // Errores con estado HTTP o de otra clase.
        "RESOURCE_EXHAUSTED (code 429): Quota exhausted for test model.\nHTTP 429 Too Many Requests",
        "API error (attempt 1): Error 503, Message: backend unavailable, Status: UNAVAILABLE",
        "API error (attempt 1): unexpected planner state transition",
        "API error (attempt 1): request failed: Post \"https://ejemplo.invalid/v1\": 502 Bad Gateway",
        // `EOF` como parte de otra palabra no es un corte de red.
        "API error (attempt 1): request failed: Post \"https://ejemplo.invalid/v1\": EOFError",
    ] {
        assert_eq!(
            clasificar_error_transporte(texto),
            None,
            "no debió clasificarse como transporte: {texto:?}"
        );
    }
}

#[test]
fn mensajes_de_transporte_son_limpios() {
    assert_eq!(TipoErrorTransporte::Red.mensaje(), MENSAJE_TRANSPORTE_RED);
    assert_eq!(
        TipoErrorTransporte::TiempoAgotado.mensaje(),
        MENSAJE_TRANSPORTE_TIEMPO_AGOTADO
    );
    for mensaje in [MENSAJE_TRANSPORTE_RED, MENSAJE_TRANSPORTE_TIEMPO_AGOTADO] {
        assert!(!mensaje.is_empty());
        let minus = mensaje.to_ascii_lowercase();
        for prohibido in ["http", "://", "googleapis", "eof", "attempt"] {
            assert!(
                !minus.contains(prohibido),
                "{mensaje:?} contiene {prohibido}"
            );
        }
    }
    assert_eq!(PROMPT_CONTINUACION, "continue");
}

#[test]
fn sanear_urls_sustituye_cada_url() {
    assert_eq!(
        sanear_urls(ERROR_POST_EOF),
        "API error (attempt 1): request failed: Post \"[url]\": EOF"
    );
    assert_eq!(
        sanear_urls("ver https://a.invalid/x?y=1 y HTTP://b.invalid/z, fin"),
        "ver [url] y [url], fin"
    );
    assert_eq!(sanear_urls("sin enlaces"), "sin enlaces");
    let saneado = sanear_urls(ERROR_BANNER_RED).to_ascii_lowercase();
    assert!(!saneado.contains("http") && !saneado.contains("googleapis"));
}

#[test]
fn error_rpc_reconoce_solo_errores_de_transporte_propios() {
    let propio = ErrorRpc {
        codigo: CODIGO_ERROR_TRANSPORTE,
        mensaje: MENSAJE_TRANSPORTE_RED.to_owned(),
        datos: Some(json!({"categoria": "transporte", "tipo": "red", "reintentable": true})),
    };
    assert_eq!(propio.tipo_transporte(), Some(TipoErrorTransporte::Red));
    let tiempo = ErrorRpc {
        codigo: CODIGO_ERROR_TRANSPORTE,
        mensaje: MENSAJE_TRANSPORTE_TIEMPO_AGOTADO.to_owned(),
        datos: Some(
            json!({"categoria": "transporte", "tipo": "tiempo_agotado", "reintentable": true}),
        ),
    };
    assert_eq!(
        tiempo.tipo_transporte(),
        Some(TipoErrorTransporte::TiempoAgotado)
    );
    for ajeno in [
        ErrorRpc {
            codigo: -32001,
            mensaje: "fallo de turno".to_owned(),
            datos: None,
        },
        ErrorRpc {
            codigo: CODIGO_ERROR_TRANSPORTE,
            mensaje: "mismo código sin categoría".to_owned(),
            datos: None,
        },
    ] {
        assert_eq!(ajeno.tipo_transporte(), None, "{ajeno:?}");
    }
}

/// Eventos recogidos durante un turno reproducido.
struct TurnoReproducido {
    eventos: Vec<EventoAcp>,
}

impl TurnoReproducido {
    fn textos_mensaje(&self) -> String {
        let mut texto = String::new();
        for ev in &self.eventos {
            if let EventoAcp::Actualizacion(a) = ev
                && let DetalleActualizacion::FragmentoMensaje {
                    contenido: BloqueContenido::Texto { texto: t },
                    ..
                } = &a.detalle
            {
                texto.push_str(t);
            }
        }
        texto
    }

    fn resultados(&self) -> Vec<&RazonParada> {
        self.eventos
            .iter()
            .filter_map(|e| match e {
                EventoAcp::Resultado(r) => Some(&r.stop_reason),
                _ => None,
            })
            .collect()
    }

    fn errores(&self) -> Vec<&ErrorRpc> {
        self.eventos
            .iter()
            .filter_map(|e| match e {
                EventoAcp::ErrorTurno(err) => Some(err),
                _ => None,
            })
            .collect()
    }

    fn sin_texto_crudo_del_error(&self) {
        let todo = format!("{:?}", self.eventos).to_ascii_lowercase();
        for prohibido in [
            "http",
            "googleapis",
            "stream reading error",
            "network issue",
            "idle timeout",
        ] {
            assert!(
                !todo.contains(prohibido),
                "un evento expone texto crudo del error ({prohibido}): {todo}"
            );
        }
    }
}

/// Envía un prompt y recoge eventos hasta el primer `Resultado` o `ErrorTurno`
/// con el turno ya cerrado (o hasta EOF).
async fn reproducir_turno(sesion: &mut SesionAcp, prompt: &str) -> TurnoReproducido {
    con_limite(sesion.enviar_mensaje(prompt, ModoEnvio::Seguir))
        .await
        .expect("enviar");
    let mut eventos = Vec::new();
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        let fin = matches!(ev, EventoAcp::Resultado(_) | EventoAcp::ErrorTurno(_));
        eventos.push(ev);
        if fin && !sesion.turno_activo() {
            break;
        }
    }
    TurnoReproducido { eventos }
}

fn datos_transporte(err: &ErrorRpc) -> &Value {
    err.datos.as_ref().expect("datos del error de transporte")
}

#[tokio::test]
async fn e2e_transporte_con_actividad_continua_una_vez_y_completa() {
    let mut cfg = config_reproducir(AgenteAcp::Antigravity, "agy-transporte-continua.log");
    // Tras el fixture, el binario de prueba acepta exactamente un prompt más y
    // responde `seguimiento: <texto>` con `end_turn`.
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_SEGUIMIENTO"),
        OsString::from("1"),
    ));
    let mut sesion = con_limite(SesionAcp::iniciar(cfg)).await.expect("iniciar");
    let turno = reproducir_turno(&mut sesion, "revisa main.rs y responde: listo").await;

    assert_eq!(
        turno.resultados(),
        vec![&RazonParada::EndTurn],
        "un solo Resultado, el de la continuación: {:?}",
        turno.eventos
    );
    assert!(turno.errores().is_empty(), "{:?}", turno.eventos);
    assert!(
        matches!(turno.eventos.last(), Some(EventoAcp::Resultado(_))),
        "el Resultado debe llegar tras la continuación: {:?}",
        turno.eventos
    );
    let texto = turno.textos_mensaje();
    assert!(texto.contains("Voy a revisar main.rs."), "{texto:?}");
    assert!(
        texto.ends_with(&format!("seguimiento: {PROMPT_CONTINUACION}")),
        "la continuación debe enviar exactamente `continue`: {texto:?}"
    );
    turno.sin_texto_crudo_del_error();
    assert!(!sesion.turno_activo());
    // Un segundo `continue` haría fallar la reproducción.
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_transporte_continuacion_que_vuelve_a_cortarse_falla_sin_reintentar() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::Antigravity,
        "agy-transporte-continua-falla.log",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("revisa main.rs y responde: listo", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    let mut eventos = Vec::new();
    let mut encolado = false;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        if !encolado {
            let est = con_limite(sesion.enviar_mensaje("seguimiento obsoleto", ModoEnvio::Seguir))
                .await
                .expect("encolar");
            assert_eq!(est, EstadoEnvio::Encolado { posicion: 1 });
            encolado = true;
        }
        let fin = matches!(ev, EventoAcp::Resultado(_) | EventoAcp::ErrorTurno(_));
        eventos.push(ev);
        if fin && !sesion.turno_activo() {
            break;
        }
    }
    let turno = TurnoReproducido { eventos };

    assert!(
        turno.resultados().is_empty(),
        "nunca se reporta como completado: {:?}",
        turno.eventos
    );
    let errores = turno.errores();
    assert_eq!(errores.len(), 1, "{:?}", turno.eventos);
    let err = errores[0];
    assert_eq!(err.codigo, CODIGO_ERROR_TRANSPORTE);
    assert_eq!(
        err.tipo_transporte(),
        Some(TipoErrorTransporte::TiempoAgotado)
    );
    assert_eq!(err.mensaje, MENSAJE_TRANSPORTE_TIEMPO_AGOTADO);
    let datos = datos_transporte(err);
    assert_eq!(datos["categoria"], "transporte");
    assert_eq!(datos["tipo"], "tiempo_agotado");
    assert_eq!(datos["reintentable"], true);
    assert_eq!(datos["llegoAlModelo"], true);
    assert_eq!(datos["continuacionIntentada"], true);
    turno.sin_texto_crudo_del_error();
    assert!(!sesion.turno_activo());
    assert_eq!(
        sesion.pendientes_seguimiento(),
        0,
        "el seguimiento queda obsoleto"
    );
    // Ni un tercer prompt ni el seguimiento obsoleto.
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_transporte_continuacion_con_error_rpc_falla_con_mensaje_limpio() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::Antigravity,
        "agy-transporte-continua-error-rpc.log",
    )))
    .await
    .expect("iniciar");
    let turno = reproducir_turno(&mut sesion, "revisa main.rs y responde: listo").await;

    assert!(turno.resultados().is_empty(), "{:?}", turno.eventos);
    let errores = turno.errores();
    assert_eq!(errores.len(), 1, "{:?}", turno.eventos);
    let err = errores[0];
    assert_eq!(err.codigo, CODIGO_ERROR_TRANSPORTE);
    assert_eq!(err.tipo_transporte(), Some(TipoErrorTransporte::Red));
    assert_eq!(err.mensaje, MENSAJE_TRANSPORTE_RED);
    let datos = datos_transporte(err);
    assert_eq!(datos["reintentable"], true);
    assert_eq!(datos["llegoAlModelo"], true);
    assert_eq!(datos["continuacionIntentada"], true);
    turno.sin_texto_crudo_del_error();
    assert!(!sesion.turno_activo());
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_transporte_sin_actividad_del_modelo_falla_sin_continuar() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::Antigravity,
        "agy-transporte-sin-modelo.log",
    )))
    .await
    .expect("iniciar");
    let turno = reproducir_turno(&mut sesion, "responde solo: listo").await;

    assert!(turno.resultados().is_empty(), "{:?}", turno.eventos);
    let errores = turno.errores();
    assert_eq!(errores.len(), 1, "{:?}", turno.eventos);
    let err = errores[0];
    assert_eq!(err.codigo, CODIGO_ERROR_TRANSPORTE);
    assert_eq!(err.tipo_transporte(), Some(TipoErrorTransporte::Red));
    assert_eq!(err.mensaje, MENSAJE_TRANSPORTE_RED);
    let datos = datos_transporte(err);
    assert_eq!(datos["reintentable"], true);
    assert_eq!(datos["llegoAlModelo"], false);
    assert_eq!(datos["continuacionIntentada"], false);
    if let Some(detalle) = datos.get("detalle").and_then(Value::as_str) {
        assert!(
            !detalle.to_ascii_lowercase().contains("http"),
            "{detalle:?}"
        );
    }
    turno.sin_texto_crudo_del_error();
    assert!(turno.textos_mensaje().is_empty());
    assert!(!sesion.turno_activo());
    // Un `continue` haría fallar la reproducción.
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_transporte_recuperado_por_el_agente_completa_sin_continuar() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::Antigravity,
        "agy-transporte-recuperado.log",
    )))
    .await
    .expect("iniciar");
    let turno = reproducir_turno(&mut sesion, "responde solo: listo").await;

    assert_eq!(turno.resultados(), vec![&RazonParada::EndTurn]);
    assert!(turno.errores().is_empty(), "{:?}", turno.eventos);
    assert_eq!(turno.textos_mensaje(), "listo");
    turno.sin_texto_crudo_del_error();
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_transporte_con_turno_interrumpido_no_continua_ni_completa() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::Antigravity,
        "agy-transporte-interrumpido.log",
    )))
    .await
    .expect("iniciar");
    con_limite(sesion.enviar_mensaje("escribe un poema", ModoEnvio::Seguir))
        .await
        .expect("enviar");
    let mut eventos = Vec::new();
    let mut interrumpido = false;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        if !interrumpido && matches!(ev, EventoAcp::Actualizacion(_)) {
            con_limite(sesion.interrumpir_turno())
                .await
                .expect("interrumpir");
            interrumpido = true;
        }
        let fin = matches!(ev, EventoAcp::Resultado(_) | EventoAcp::ErrorTurno(_));
        eventos.push(ev);
        if fin && !sesion.turno_activo() {
            break;
        }
    }
    let turno = TurnoReproducido { eventos };
    assert!(interrumpido);
    assert!(
        !turno.resultados().contains(&&RazonParada::EndTurn),
        "un corte de red no se reporta como turno completado: {:?}",
        turno.eventos
    );
    turno.sin_texto_crudo_del_error();
    assert!(!sesion.turno_activo());
    // Un `continue` haría fallar la reproducción.
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_opencode_no_aplica_la_deteccion_de_transporte() {
    let mut sesion = con_limite(SesionAcp::iniciar(config_reproducir(
        AgenteAcp::OpenCode,
        "agy-transporte-sin-modelo.log",
    )))
    .await
    .expect("iniciar");
    let turno = reproducir_turno(&mut sesion, "responde solo: listo").await;
    assert_eq!(turno.resultados(), vec![&RazonParada::EndTurn]);
    assert!(turno.errores().is_empty());
    assert_eq!(turno.textos_mensaje(), ERROR_POST_EOF);
    assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
}
