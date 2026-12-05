//! Tests unitarios de traducción y pruebas de punta a punta para la interfaz unificada de agentes.
//!
//! Reutiliza las capturas saneadas de `tests/fixtures/` y los binarios auxiliares
//! `claude_prueba` y `acp_prueba`.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aether_proveedores::acp::{
    self, AgenteAcp, ConfigAcp, DecisionPermiso, ErrorAcp, ErrorRpc, EventoAcp, IdRpc, MensajeRpc,
    OpcionPermiso, RazonParada, ResultadoTurno as ResultadoAcp, TipoOpcionPermiso,
};
use aether_proveedores::agente::{
    ConfigAgente, DecisionAgente, ErrorAgente, EstadoHerramienta, EventoAgente, IdAprobacion,
    LecturaCuota, MAX_BYTES_SALIDA_RESUMIDA, MENSAJE_DENEGACION_POR_DEFECTO, OpcionesAprobacion,
    RazonFinTurno, SesionAgente, TraductorClaude, detectar_cuota_agotada, resolver_decision_acp,
    resolver_decision_claude, sesion_lista_acp, traducir_acp, traducir_claude,
};
use aether_proveedores::claude::{
    self, BloqueAsistente, BloqueUsuario, ConfigClaude, ContenidoHerramienta, DecisionAprobacion,
    DeltaBloque, DeltaStream, ErrorClaude, EventoClaude, EventoStream, MensajeAsistente,
    MensajeUsuario, RespuestaControl, ResultadoTurno as ResultadoClaude,
    SolicitudAprobacion as SolicitudClaude,
};
use aether_proveedores::{EstadoEnvio, ModoEnvio};
use serde_json::json;

const BIN_CLAUDE: &str = env!("CARGO_BIN_EXE_claude_prueba");
const BIN_ACP: &str = env!("CARGO_BIN_EXE_acp_prueba");

fn ruta_fixture_claude(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(nombre)
}

fn ruta_fixture_acp(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("acp")
        .join(nombre)
}

fn leer_fixture_claude(nombre: &str) -> String {
    std::fs::read_to_string(ruta_fixture_claude(nombre)).expect("leer fixture de Claude")
}

fn leer_fixture_acp(nombre: &str) -> String {
    std::fs::read_to_string(ruta_fixture_acp(nombre)).expect("leer fixture ACP")
}

fn config_claude_reproducir(fixture: &str) -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: OsString::from(BIN_CLAUDE),
        ..ConfigClaude::default()
    };
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta_fixture_claude(fixture).into_os_string(),
    ));
    ConfigAgente::Claude(cfg)
}

fn config_acp_modo(agente: AgenteAcp, modo: &str) -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(agente);
    cfg.programa = OsString::from(BIN_ACP);
    cfg.env
        .push((OsString::from("AETHER_PRUEBA_MODO"), OsString::from(modo)));
    ConfigAgente::Acp(cfg)
}

fn config_acp_reproducir(agente: AgenteAcp, fixture: &str) -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(agente);
    cfg.programa = OsString::from(BIN_ACP);
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta_fixture_acp(fixture).into_os_string(),
    ));
    ConfigAgente::Acp(cfg)
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .expect("tiempo agotado en test")
}

fn traducir_log_claude(nombre: &str) -> Vec<EventoAgente> {
    let texto = leer_fixture_claude(nombre);
    let mut traductor = TraductorClaude::new();
    let mut salida = Vec::new();
    for linea in texto.lines().filter(|l| !l.trim().is_empty()) {
        if linea.starts_with("## ") || linea.starts_with("<< ") {
            continue;
        }
        let cuerpo = linea.strip_prefix(">> ").unwrap_or(linea);
        let ev = claude::decodificar_str(cuerpo).expect("decodificar línea Claude");
        salida.extend(traductor.traducir(ev));
    }
    salida
}

fn traducir_log_acp(nombre: &str) -> Vec<EventoAgente> {
    let texto = leer_fixture_acp(nombre);
    let mut salida = Vec::new();
    for linea in texto.lines().filter_map(|l| l.strip_prefix(">> ")) {
        let msg = acp::decodificar_str(linea).expect("decodificar línea ACP");
        match msg {
            MensajeRpc::RespuestaOk {
                id: IdRpc::Numero(2),
                resultado,
            } => {
                let info = acp::decodificar_respuesta_nueva_sesion(&resultado)
                    .expect("decodificar session/new");
                salida.push(sesion_lista_acp(&info));
            }
            MensajeRpc::RespuestaOk {
                id: IdRpc::Numero(3),
                resultado,
            } => {
                let res =
                    acp::decodificar_respuesta_prompt(&resultado).expect("decodificar prompt");
                salida.extend(traducir_acp(EventoAcp::Resultado(res)));
            }
            MensajeRpc::ActualizacionSesion(act) => {
                salida.extend(traducir_acp(EventoAcp::Actualizacion(act)));
            }
            MensajeRpc::SolicitudPermiso(sol) => {
                salida.extend(traducir_acp(EventoAcp::SolicitudPermiso(sol)));
            }
            MensajeRpc::PeticionNoSoportada { id, metodo, params } => {
                salida.extend(traducir_acp(EventoAcp::PeticionNoSoportada {
                    id,
                    metodo,
                    params,
                }));
            }
            MensajeRpc::Desconocido(v) => {
                salida.extend(traducir_acp(EventoAcp::Desconocido(v)));
            }
            MensajeRpc::RespuestaOk { .. } | MensajeRpc::RespuestaError { .. } => {}
        }
    }
    salida
}

fn id_aprobacion_claude_sintetico(request_id: &str) -> IdAprobacion {
    let eventos = traducir_claude(EventoClaude::SolicitudAprobacion(SolicitudClaude {
        request_id: request_id.to_owned(),
        tool_name: "Write".to_owned(),
        display_name: Some("Write".to_owned()),
        tool_use_id: None,
        descripcion: Some("archivo.txt".to_owned()),
        entrada: json!({"file_path": "archivo.txt"}),
        sugerencias: Vec::new(),
    }));
    match eventos.into_iter().next() {
        Some(EventoAgente::SolicitudAprobacion { id, .. }) => id,
        otro => panic!("se esperaba SolicitudAprobacion, llegó {otro:?}"),
    }
}

// Configuración, capacidades y conversión de errores.

#[test]
fn configuracion_y_capacidades_por_proveedor() {
    let cfg_claude: ConfigAgente = ConfigClaude::default().into();
    assert!(matches!(cfg_claude, ConfigAgente::Claude(_)));
    assert_eq!(cfg_claude.capacidades(), claude::capacidades());
    assert!(cfg_claude.capacidades().reanudar_sesion);
    assert!(!cfg_claude.capacidades().steering);

    let cfg_oc: ConfigAgente = ConfigAcp::opencode().into();
    assert!(matches!(cfg_oc, ConfigAgente::Acp(_)));
    assert_eq!(cfg_oc.capacidades(), acp::capacidades());
    assert!(!cfg_oc.capacidades().reanudar_sesion);

    let cfg_agy = ConfigAgente::Acp(ConfigAcp::antigravity());
    assert_eq!(cfg_agy.capacidades(), acp::capacidades());

    let err_c: ErrorAgente = ErrorClaude::SinTurnoActivo.into();
    assert!(matches!(
        err_c,
        ErrorAgente::Claude(ErrorClaude::SinTurnoActivo)
    ));

    let err_a: ErrorAgente = ErrorAcp::SinTurnoActivo.into();
    assert!(matches!(err_a, ErrorAgente::Acp(ErrorAcp::SinTurnoActivo)));
}

// Traducción pura de Claude y deduplicación de texto.

#[test]
fn traducir_claude_fixture_simple_deduplica_parciales() {
    let eventos = traducir_log_claude("simple.ndjson");

    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoAgente::SesionLista { session_id, modelo }
            if session_id == "00000000-0000-4000-8000-000000000003"
                && modelo.as_deref() == Some("claude-haiku-5-5")
    )));
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, EventoAgente::LimiteTasa(_)))
    );

    let parciales: Vec<&str> = eventos
        .iter()
        .filter_map(|e| match e {
            EventoAgente::TextoParcial { texto } => Some(texto.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(parciales, vec!["list", "o"]);

    // Claude emitió el mensaje completo tras los deltas parciales; no debe duplicarse.
    assert!(
        !eventos
            .iter()
            .any(|e| matches!(e, EventoAgente::MensajeCompleto { .. })),
        "no debe emitir MensajeCompleto cuando ya hubo TextoParcial para el mismo mensaje: {eventos:?}"
    );

    assert!(eventos.iter().any(|e| matches!(
        e,
        EventoAgente::Uso {
            tokens_entrada: Some(2),
            tokens_salida: Some(4),
            tokens_total: None,
            costo_usd: Some(c),
        } if *c > 0.0
    )));

    assert_eq!(
        eventos.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Completado,
            mensaje_error: None,
        })
    );
}

#[test]
fn traducir_claude_fixture_aprobacion_allow_y_deny() {
    let allow = traducir_log_claude("aprobacion-allow.log");
    assert!(allow.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaIniciada { id, nombre, titulo, tipo }
            if id == "toolu_000000000000000000000001"
                && nombre == "Write"
                && titulo.as_deref() == Some("C:\\repo\\allow.txt")
                && tipo.is_none()
    )));
    assert!(allow.iter().any(|e| matches!(
        e,
        EventoAgente::SolicitudAprobacion { herramienta, descripcion, opciones, .. }
            if herramienta == "Write"
                && descripcion == "Write: allow.txt"
                && *opciones == OpcionesAprobacion {
                    permitir_una_vez: true,
                    permitir_siempre: false,
                    denegar: true,
                }
    )));
    assert!(allow.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            id,
            estado: EstadoHerramienta::Completada,
            salida: Some(s),
        } if id == "toolu_000000000000000000000001" && s.contains("allow.txt")
    )));
    // Sin deltas previos, el texto del asistente sale como MensajeCompleto.
    assert!(allow.iter().any(|e| matches!(
        e,
        EventoAgente::MensajeCompleto { texto } if texto.contains("allow.txt")
    )));
    assert!(
        !allow
            .iter()
            .any(|e| matches!(e, EventoAgente::TextoParcial { .. }))
    );
    // Los bloques de pensamiento vacíos no producen ruido.
    assert!(
        !allow
            .iter()
            .any(|e| matches!(e, EventoAgente::Pensamiento { texto } if texto.is_empty()))
    );
    assert_eq!(
        allow.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Completado,
            mensaje_error: None,
        })
    );

    let deny = traducir_log_claude("aprobacion-deny.log");
    assert!(deny.iter().any(|e| matches!(
        e,
        EventoAgente::SolicitudAprobacion { herramienta, descripcion, .. }
            if herramienta == "Write" && descripcion == "Write: deny.txt"
    )));
    assert!(deny.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            estado: EstadoHerramienta::Fallida,
            salida: Some(s),
            ..
        } if s.contains("rechazó")
    )));
    assert_eq!(
        deny.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Completado,
            mensaje_error: None,
        })
    );
}

#[test]
fn traducir_claude_fixture_cancelar_permiso_y_casos_borde() {
    let cancelar = traducir_log_claude("cancelar.log");
    assert_eq!(
        cancelar.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Cancelado,
            mensaje_error: None,
        })
    );

    let permiso = traducir_log_claude("permiso.ndjson");
    assert!(
        permiso
            .iter()
            .any(|e| matches!(e, EventoAgente::Aviso { texto } if texto.contains("Write")))
    );
    assert!(permiso.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            estado: EstadoHerramienta::Fallida,
            ..
        }
    )));

    // Línea cruda, desconocido y error de control.
    assert_eq!(
        traducir_claude(EventoClaude::LineaCruda("advertencia".to_owned())),
        vec![EventoAgente::Aviso {
            texto: "advertencia".to_owned(),
        }]
    );
    let futuro = json!({"type": "evento_futuro", "n": 1});
    assert_eq!(
        traducir_claude(EventoClaude::Desconocido(futuro.clone())),
        vec![EventoAgente::Otro(futuro)]
    );
    let err_ctrl = traducir_claude(EventoClaude::RespuestaControl(RespuestaControl {
        request_id: "req-1".to_owned(),
        subtype: "error".to_owned(),
        payload: None,
        error: Some("control rechazado".to_owned()),
    }));
    assert!(matches!(
        err_ctrl.as_slice(),
        [EventoAgente::Aviso { texto }] if texto.contains("control rechazado")
    ));

    // Razones de fin de turno: Error, LimiteTokens, Rechazo.
    let resultado_base = ResultadoClaude {
        subtype: "error_during_execution".to_owned(),
        es_error: true,
        resultado: None,
        errores: vec!["fallo interno".to_owned()],
        session_id: None,
        stop_reason: None,
        terminal_reason: None,
        num_turns: None,
        duracion_ms: None,
        duracion_api_ms: None,
        costo_total_usd: None,
        uso: None,
        permisos_denegados: Vec::new(),
    };
    assert_eq!(
        traducir_claude(EventoClaude::Resultado(resultado_base.clone())),
        vec![EventoAgente::FinTurno {
            razon: RazonFinTurno::Error,
            mensaje_error: Some("fallo interno".to_owned()),
        }]
    );
    assert_eq!(
        traducir_claude(EventoClaude::Resultado(ResultadoClaude {
            subtype: "success".to_owned(),
            es_error: false,
            errores: Vec::new(),
            stop_reason: Some("max_tokens".to_owned()),
            ..resultado_base.clone()
        })),
        vec![EventoAgente::FinTurno {
            razon: RazonFinTurno::LimiteTokens,
            mensaje_error: None,
        }]
    );
    assert_eq!(
        traducir_claude(EventoClaude::Resultado(ResultadoClaude {
            subtype: "success".to_owned(),
            es_error: false,
            errores: Vec::new(),
            stop_reason: Some("refusal".to_owned()),
            ..resultado_base
        })),
        vec![EventoAgente::FinTurno {
            razon: RazonFinTurno::Rechazo,
            mensaje_error: None,
        }]
    );

    // Truncado seguro en límite UTF-8 para salida de herramienta extensa.
    let texto_largo = "ñáéíóú".repeat(120);
    let truncado = traducir_claude(EventoClaude::Usuario(MensajeUsuario {
        bloques: vec![BloqueUsuario::ResultadoHerramienta {
            tool_use_id: "toolu_largo".to_owned(),
            contenido: ContenidoHerramienta::Texto(texto_largo),
            es_error: false,
        }],
        session_id: None,
        parent_tool_use_id: None,
    }));
    match truncado.as_slice() {
        [
            EventoAgente::HerramientaActualizada {
                salida: Some(s), ..
            },
        ] => {
            assert!(s.len() <= MAX_BYTES_SALIDA_RESUMIDA);
            assert!(s.ends_with("..."));
        }
        otro => panic!("esperaba HerramientaActualizada truncada, llegó {otro:?}"),
    }

    // Deduplicación cuando `assistant` llega después de `message_stop` y un
    // segundo mensaje distinto sin streaming sí emite MensajeCompleto.
    let mut traductor = TraductorClaude::new();
    assert!(
        traductor
            .traducir(EventoClaude::EventoStream(EventoStream {
                session_id: None,
                parent_tool_use_id: None,
                api_message_id: Some("msg_1".to_owned()),
                evento: DeltaStream::MessageStart {
                    id: Some("msg_1".to_owned()),
                    modelo: None,
                },
            }))
            .is_empty()
    );
    assert_eq!(
        traductor.traducir(EventoClaude::EventoStream(EventoStream {
            session_id: None,
            parent_tool_use_id: None,
            api_message_id: Some("msg_1".to_owned()),
            evento: DeltaStream::ContentBlockDelta {
                index: 0,
                delta: DeltaBloque::Texto {
                    texto: "hola".to_owned(),
                },
            },
        })),
        vec![EventoAgente::TextoParcial {
            texto: "hola".to_owned(),
        }]
    );
    assert!(
        traductor
            .traducir(EventoClaude::EventoStream(EventoStream {
                session_id: None,
                parent_tool_use_id: None,
                api_message_id: Some("msg_1".to_owned()),
                evento: DeltaStream::MessageStop,
            }))
            .is_empty()
    );
    assert!(
        traductor
            .traducir(EventoClaude::Asistente(MensajeAsistente {
                id: Some("msg_1".to_owned()),
                modelo: None,
                bloques: vec![BloqueAsistente::Texto {
                    texto: "hola".to_owned(),
                }],
                stop_reason: None,
                uso: None,
                session_id: None,
                parent_tool_use_id: None,
                abortado: false,
            }))
            .is_empty()
    );
    assert_eq!(
        traductor.traducir(EventoClaude::Asistente(MensajeAsistente {
            id: Some("msg_2".to_owned()),
            modelo: None,
            bloques: vec![BloqueAsistente::Texto {
                texto: "segundo".to_owned(),
            }],
            stop_reason: None,
            uso: None,
            session_id: None,
            parent_tool_use_id: None,
            abortado: false,
        })),
        vec![EventoAgente::MensajeCompleto {
            texto: "segundo".to_owned(),
        }]
    );
}

// Traducción pura de ACP (OpenCode y Antigravity).

#[test]
fn traducir_acp_fixtures_opencode_y_antigravity() {
    // OpenCode simple.
    let oc_simple = traducir_log_acp("opencode-simple.log");
    assert_eq!(
        oc_simple.first(),
        Some(&EventoAgente::SesionLista {
            session_id: "ses_000000000000000000000001".to_owned(),
            modelo: Some("opencode/modelo-a".to_owned()),
        })
    );
    assert!(
        oc_simple
            .iter()
            .any(|e| matches!(e, EventoAgente::Pensamiento { texto } if !texto.is_empty()))
    );
    assert!(
        oc_simple
            .iter()
            .any(|e| matches!(e, EventoAgente::TextoParcial { texto } if texto == "listo"))
    );
    assert!(oc_simple.iter().any(|e| matches!(
        e,
        EventoAgente::Uso {
            tokens_entrada: Some(8324),
            tokens_salida: Some(3),
            tokens_total: Some(9755),
            ..
        }
    )));
    assert_eq!(
        oc_simple.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Completado,
            mensaje_error: None,
        })
    );

    // OpenCode allow y deny.
    let oc_allow = traducir_log_acp("opencode-allow.log");
    assert!(oc_allow.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaIniciada {
            id,
            nombre,
            tipo,
            ..
        } if id == "call_000000000000000000000001"
            && nombre == "write"
            && tipo.as_deref() == Some("edit")
    )));
    assert!(oc_allow.iter().any(|e| matches!(
        e,
        EventoAgente::SolicitudAprobacion { herramienta, descripcion, opciones, .. }
            if herramienta == "write"
                && descripcion == "write: allow.txt"
                && *opciones == OpcionesAprobacion {
                    permitir_una_vez: true,
                    permitir_siempre: true,
                    denegar: true,
                }
    )));
    assert!(oc_allow.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            estado: EstadoHerramienta::Completada,
            salida: Some(s),
            ..
        } if s.contains("allow.txt")
    )));
    assert_eq!(
        oc_allow.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Completado,
            mensaje_error: None,
        })
    );

    let oc_deny = traducir_log_acp("opencode-deny.log");
    assert!(oc_deny.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            estado: EstadoHerramienta::Fallida,
            salida: Some(s),
            ..
        } if s.contains("declined")
    )));
    assert_eq!(
        oc_deny.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Cancelado,
            mensaje_error: None,
        })
    );

    // Antigravity simple, cmdallow, cmddeny y cancel.
    let agy_simple = traducir_log_acp("agy-simple.log");
    assert_eq!(
        agy_simple.first(),
        Some(&EventoAgente::SesionLista {
            session_id: "00000000-0000-4000-8000-000000000101".to_owned(),
            modelo: Some("gemini-4-neon-high".to_owned()),
        })
    );
    assert_eq!(
        agy_simple.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Completado,
            mensaje_error: None,
        })
    );

    let agy_allow = traducir_log_acp("agy-cmdallow.log");
    assert!(agy_allow.iter().any(|e| matches!(
        e,
        EventoAgente::SolicitudAprobacion { herramienta, descripcion, opciones, .. }
            if herramienta == "run_command"
                && descripcion == "run_command: echo hola > cmd-allow.txt"
                && *opciones == OpcionesAprobacion {
                    permitir_una_vez: true,
                    permitir_siempre: false,
                    denegar: true,
                }
    )));
    assert!(agy_allow.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            estado: EstadoHerramienta::Completada,
            salida: Some(s),
            ..
        } if s.contains("code 0")
    )));

    let agy_deny = traducir_log_acp("agy-cmddeny.log");
    assert!(agy_deny.iter().any(|e| matches!(
        e,
        EventoAgente::HerramientaActualizada {
            estado: EstadoHerramienta::Fallida,
            salida: Some(s),
            ..
        } if s.contains("denied")
    )));

    let agy_cancel = traducir_log_acp("agy-cancel.log");
    assert_eq!(
        agy_cancel.last(),
        Some(&EventoAgente::FinTurno {
            razon: RazonFinTurno::Cancelado,
            mensaje_error: None,
        })
    );

    // Casos borde de traducción ACP.
    assert_eq!(
        traducir_acp(EventoAcp::ErrorTurno(ErrorRpc {
            codigo: -32001,
            mensaje: "fallo de turno".to_owned(),
            datos: None,
        })),
        vec![EventoAgente::FinTurno {
            razon: RazonFinTurno::Error,
            mensaje_error: Some("(-32001) fallo de turno".to_owned()),
        }]
    );
    assert!(matches!(
        traducir_acp(EventoAcp::PeticionNoSoportada {
            id: IdRpc::Numero(7),
            metodo: "fs/read_text_file".to_owned(),
            params: json!({}),
        })
        .as_slice(),
        [EventoAgente::Aviso { texto }] if texto.contains("fs/read_text_file")
    ));
    assert_eq!(
        traducir_acp(EventoAcp::LineaCruda("cruda".to_owned())),
        vec![EventoAgente::Aviso {
            texto: "cruda".to_owned(),
        }]
    );
    let desc = json!({"jsonrpc": "2.0", "method": "futuro"});
    assert_eq!(
        traducir_acp(EventoAcp::Desconocido(desc.clone())),
        vec![EventoAgente::Otro(desc)]
    );
    for (razon_acp, esperado) in [
        (RazonParada::MaxTokens, RazonFinTurno::LimiteTokens),
        (RazonParada::Refusal, RazonFinTurno::Rechazo),
        (
            RazonParada::Otro("propia".to_owned()),
            RazonFinTurno::Otro("propia".to_owned()),
        ),
    ] {
        assert_eq!(
            traducir_acp(EventoAcp::Resultado(ResultadoAcp {
                stop_reason: razon_acp,
                uso: None,
                meta: None,
            })),
            vec![EventoAgente::FinTurno {
                razon: esperado,
                mensaje_error: None,
            }]
        );
    }
}

// Resolución de decisiones de aprobación por proveedor.

#[test]
fn resolver_decisiones_claude_y_acp() {
    // Claude Code.
    assert_eq!(
        resolver_decision_claude(DecisionAgente::Permitir).expect("permitir Claude"),
        DecisionAprobacion::Permitir {
            entrada_actualizada: None,
        }
    );
    assert!(matches!(
        resolver_decision_claude(DecisionAgente::PermitirSiempre),
        Err(ErrorAgente::OpcionNoDisponible("permitir_siempre"))
    ));
    assert_eq!(
        resolver_decision_claude(DecisionAgente::Denegar { mensaje: None })
            .expect("denegar por defecto"),
        DecisionAprobacion::Denegar {
            mensaje: MENSAJE_DENEGACION_POR_DEFECTO.to_owned(),
        }
    );
    assert_eq!(
        resolver_decision_claude(DecisionAgente::Denegar {
            mensaje: Some("   ".to_owned()),
        })
        .expect("denegar vacío usa defecto"),
        DecisionAprobacion::Denegar {
            mensaje: MENSAJE_DENEGACION_POR_DEFECTO.to_owned(),
        }
    );
    assert_eq!(
        resolver_decision_claude(DecisionAgente::Denegar {
            mensaje: Some("motivo propio".to_owned()),
        })
        .expect("denegar con motivo"),
        DecisionAprobacion::Denegar {
            mensaje: "motivo propio".to_owned(),
        }
    );

    // ACP estilo OpenCode (once / always / reject).
    let opciones_oc = vec![
        OpcionPermiso {
            option_id: "once".to_owned(),
            nombre: "Allow once".to_owned(),
            tipo: TipoOpcionPermiso::AllowOnce,
        },
        OpcionPermiso {
            option_id: "always".to_owned(),
            nombre: "Always allow".to_owned(),
            tipo: TipoOpcionPermiso::AllowAlways,
        },
        OpcionPermiso {
            option_id: "reject".to_owned(),
            nombre: "Reject".to_owned(),
            tipo: TipoOpcionPermiso::RejectOnce,
        },
    ];
    assert_eq!(
        resolver_decision_acp(&DecisionAgente::Permitir, &opciones_oc).expect("once"),
        DecisionPermiso::Seleccionar {
            option_id: "once".to_owned(),
        }
    );
    assert_eq!(
        resolver_decision_acp(&DecisionAgente::PermitirSiempre, &opciones_oc).expect("always"),
        DecisionPermiso::Seleccionar {
            option_id: "always".to_owned(),
        }
    );
    assert_eq!(
        resolver_decision_acp(&DecisionAgente::Denegar { mensaje: None }, &opciones_oc)
            .expect("reject"),
        DecisionPermiso::Seleccionar {
            option_id: "reject".to_owned(),
        }
    );

    // ACP estilo Antigravity (sin allow_always).
    let opciones_agy = vec![
        OpcionPermiso {
            option_id: "allow".to_owned(),
            nombre: "Allow".to_owned(),
            tipo: TipoOpcionPermiso::AllowOnce,
        },
        OpcionPermiso {
            option_id: "deny".to_owned(),
            nombre: "Deny".to_owned(),
            tipo: TipoOpcionPermiso::RejectOnce,
        },
    ];
    assert!(matches!(
        resolver_decision_acp(&DecisionAgente::PermitirSiempre, &opciones_agy),
        Err(ErrorAgente::OpcionNoDisponible("permitir_siempre"))
    ));

    // ACP sin opción reject: Denegar cancela la solicitud.
    let solo_allow = vec![OpcionPermiso {
        option_id: "allow".to_owned(),
        nombre: "Allow".to_owned(),
        tipo: TipoOpcionPermiso::AllowOnce,
    }];
    assert_eq!(
        resolver_decision_acp(&DecisionAgente::Denegar { mensaje: None }, &solo_allow)
            .expect("cancelar sin reject"),
        DecisionPermiso::Cancelar
    );

    // ACP sin allow_once: Permitir devuelve OpcionNoDisponible.
    let sin_once = vec![OpcionPermiso {
        option_id: "always".to_owned(),
        nombre: "Always".to_owned(),
        tipo: TipoOpcionPermiso::AllowAlways,
    }];
    assert!(matches!(
        resolver_decision_acp(&DecisionAgente::Permitir, &sin_once),
        Err(ErrorAgente::OpcionNoDisponible("permitir_una_vez"))
    ));

    // ACP con RejectAlways como respaldo de Denegar.
    let con_reject_always = vec![OpcionPermiso {
        option_id: "never".to_owned(),
        nombre: "Never".to_owned(),
        tipo: TipoOpcionPermiso::RejectAlways,
    }];
    assert_eq!(
        resolver_decision_acp(
            &DecisionAgente::Denegar { mensaje: None },
            &con_reject_always
        )
        .expect("reject always"),
        DecisionPermiso::Seleccionar {
            option_id: "never".to_owned(),
        }
    );
}

// Integración E2E sobre SesionAgente con Claude Code.

#[tokio::test]
async fn e2e_claude_turno_simple() {
    let mut sesion = con_limite(SesionAgente::iniciar(config_claude_reproducir(
        "simple.ndjson",
    )))
    .await
    .expect("iniciar sesión Claude");

    assert_eq!(sesion.capacidades(), claude::capacidades());
    assert!(sesion.pid().is_some());
    assert!(!sesion.turno_activo());

    let estado = con_limite(sesion.enviar_mensaje("responde listo", ModoEnvio::Seguir))
        .await
        .expect("enviar mensaje");
    assert_eq!(estado, EstadoEnvio::Enviado);

    let mut vio_lista = false;
    let mut parciales = String::new();
    let mut vio_completo = false;
    let mut vio_uso = false;
    let mut vio_fin = false;

    while let Some(ev) = con_limite(sesion.siguiente_evento())
        .await
        .expect("leer evento")
    {
        match ev {
            EventoAgente::SesionLista { session_id, modelo } => {
                assert_eq!(session_id, "00000000-0000-4000-8000-000000000003");
                assert_eq!(modelo.as_deref(), Some("claude-haiku-5-5"));
                vio_lista = true;
            }
            EventoAgente::TextoParcial { texto } => parciales.push_str(&texto),
            EventoAgente::MensajeCompleto { .. } => vio_completo = true,
            EventoAgente::Uso {
                tokens_entrada,
                tokens_salida,
                ..
            } => {
                assert_eq!(tokens_entrada, Some(2));
                assert_eq!(tokens_salida, Some(4));
                vio_uso = true;
            }
            EventoAgente::FinTurno {
                razon,
                mensaje_error,
            } => {
                assert_eq!(razon, RazonFinTurno::Completado);
                assert!(mensaje_error.is_none());
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }

    assert!(vio_lista && vio_uso && vio_fin);
    assert_eq!(parciales, "listo");
    assert!(
        !vio_completo,
        "no debe duplicar texto ya recibido en deltas"
    );
    assert_eq!(
        sesion.session_id(),
        Some("00000000-0000-4000-8000-000000000003")
    );
    assert!(!sesion.turno_activo());
    let _ = sesion.stderr_reciente();

    let term = con_limite(sesion.cerrar()).await.expect("cerrar");
    assert!(term.exito());
    assert!(sesion.terminacion_actual().is_some_and(|t| t.exito()));
}

#[tokio::test]
async fn e2e_claude_aprobacion_permitir_y_denegar() {
    // Allow.
    let mut sesion_allow = con_limite(SesionAgente::iniciar(config_claude_reproducir(
        "aprobacion-allow.log",
    )))
    .await
    .expect("iniciar allow");
    con_limite(sesion_allow.enviar_mensaje("crea allow.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_aprobacion = false;
    let mut vio_completada = false;
    let mut vio_mensaje = false;
    let mut vio_fin = false;

    while let Some(ev) = con_limite(sesion_allow.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAgente::SolicitudAprobacion {
                id,
                herramienta,
                descripcion,
                opciones,
            } => {
                assert_eq!(herramienta, "Write");
                assert_eq!(descripcion, "Write: allow.txt");
                assert!(
                    opciones.permitir_una_vez && !opciones.permitir_siempre && opciones.denegar
                );
                assert_eq!(sesion_allow.aprobaciones_pendientes(), 1);
                vio_aprobacion = true;

                // PermitirSiempre no está disponible en Claude y conserva la solicitud pendiente.
                assert!(matches!(
                    sesion_allow
                        .responder_aprobacion(&id, DecisionAgente::PermitirSiempre)
                        .await,
                    Err(ErrorAgente::OpcionNoDisponible("permitir_siempre"))
                ));
                assert_eq!(sesion_allow.aprobaciones_pendientes(), 1);

                con_limite(sesion_allow.responder_aprobacion(&id, DecisionAgente::Permitir))
                    .await
                    .expect("permitir");
                assert_eq!(sesion_allow.aprobaciones_pendientes(), 0);

                // Doble respuesta rechazada.
                assert!(matches!(
                    sesion_allow
                        .responder_aprobacion(&id, DecisionAgente::Permitir)
                        .await,
                    Err(ErrorAgente::AprobacionDesconocida(_))
                ));
            }
            EventoAgente::HerramientaActualizada {
                estado: EstadoHerramienta::Completada,
                ..
            } => vio_completada = true,
            EventoAgente::MensajeCompleto { texto } if texto.contains("allow.txt") => {
                vio_mensaje = true;
            }
            EventoAgente::FinTurno {
                razon: RazonFinTurno::Completado,
                ..
            } => {
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_aprobacion && vio_completada && vio_mensaje && vio_fin);
    assert!(
        con_limite(sesion_allow.cerrar())
            .await
            .expect("cerrar")
            .exito()
    );

    // Deny usando mensaje por defecto (`None`).
    let mut sesion_deny = con_limite(SesionAgente::iniciar(config_claude_reproducir(
        "aprobacion-deny.log",
    )))
    .await
    .expect("iniciar deny");
    con_limite(sesion_deny.enviar_mensaje("crea deny.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_fallida = false;
    let mut vio_fin_deny = false;
    while let Some(ev) = con_limite(sesion_deny.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAgente::SolicitudAprobacion { id, .. } => {
                con_limite(
                    sesion_deny
                        .responder_aprobacion(&id, DecisionAgente::Denegar { mensaje: None }),
                )
                .await
                .expect("denegar");
            }
            EventoAgente::HerramientaActualizada {
                estado: EstadoHerramienta::Fallida,
                ..
            } => vio_fallida = true,
            EventoAgente::FinTurno {
                razon: RazonFinTurno::Completado,
                ..
            } => {
                vio_fin_deny = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_fallida && vio_fin_deny);
    assert!(
        con_limite(sesion_deny.cerrar())
            .await
            .expect("cerrar")
            .exito()
    );
}

#[tokio::test]
async fn e2e_claude_interrupcion_y_cancelacion() {
    let mut sesion = con_limite(SesionAgente::iniciar(config_claude_reproducir(
        "cancelar.log",
    )))
    .await
    .expect("iniciar");

    assert!(matches!(
        sesion.enviar_mensaje("dirigir", ModoEnvio::Dirigir).await,
        Err(ErrorAgente::Claude(ErrorClaude::CapacidadNoSoportada(
            "steering"
        )))
    ));

    con_limite(sesion.enviar_mensaje("cuenta del 1 al 300", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut interrumpido = false;
    let mut vio_cancelado = false;
    while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoAgente::SesionLista { .. } if !interrumpido => {
                con_limite(sesion.interrumpir_turno())
                    .await
                    .expect("interrumpir");
                interrumpido = true;
            }
            EventoAgente::FinTurno {
                razon,
                mensaje_error,
            } => {
                assert_eq!(razon, RazonFinTurno::Cancelado);
                assert!(mensaje_error.is_none());
                vio_cancelado = true;
                break;
            }
            _ => {}
        }
    }
    assert!(interrumpido && vio_cancelado);
    let _ = con_limite(sesion.cerrar()).await.expect("cerrar");

    // Cancelación forzada de proceso terco.
    let mut cfg_terco = ConfigClaude {
        programa: OsString::from(BIN_CLAUDE),
        plazo_amable: Some(Duration::from_millis(150)),
        ..ConfigClaude::default()
    };
    cfg_terco.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("terco"),
    ));
    let mut terco = con_limite(SesionAgente::iniciar(ConfigAgente::Claude(cfg_terco)))
        .await
        .expect("iniciar terco");
    con_limite(terco.enviar_mensaje("trabaja", ModoEnvio::Seguir))
        .await
        .expect("enviar terco");
    let primero = con_limite(terco.siguiente_evento())
        .await
        .expect("evento terco");
    assert!(matches!(primero, Some(EventoAgente::SesionLista { .. })));

    let term = con_limite(terco.cancelar()).await.expect("cancelar terco");
    assert!(term.forzada);
    assert!(!term.exito());
}

// Integración E2E sobre SesionAgente con ACP (OpenCode y Antigravity).

#[tokio::test]
async fn e2e_acp_turno_simple_opencode_y_antigravity() {
    for (agente, fixture, sid_esperado, modelo_esperado) in [
        (
            AgenteAcp::OpenCode,
            "opencode-simple.log",
            "ses_000000000000000000000001",
            "opencode/modelo-a",
        ),
        (
            AgenteAcp::Antigravity,
            "agy-simple.log",
            "00000000-0000-4000-8000-000000000101",
            "gemini-4-neon-high",
        ),
    ] {
        let mut sesion = con_limite(SesionAgente::iniciar(config_acp_reproducir(
            agente, fixture,
        )))
        .await
        .expect("iniciar ACP");

        assert_eq!(sesion.capacidades(), acp::capacidades());
        assert_eq!(sesion.session_id(), Some(sid_esperado));

        // Primer evento emitido tras iniciar debe ser SesionLista con session_id y modelo.
        let inicial = con_limite(sesion.siguiente_evento())
            .await
            .expect("evento inicial")
            .expect("SesionLista");
        assert_eq!(
            inicial,
            EventoAgente::SesionLista {
                session_id: sid_esperado.to_owned(),
                modelo: Some(modelo_esperado.to_owned()),
            }
        );

        let envio = con_limite(sesion.enviar_mensaje("responde solo: listo", ModoEnvio::Seguir))
            .await
            .expect("enviar prompt");
        assert_eq!(envio, EstadoEnvio::Enviado);

        let mut texto = String::new();
        let mut vio_uso = false;
        let mut vio_fin = false;
        while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoAgente::TextoParcial { texto: t } => texto.push_str(&t),
                EventoAgente::Uso { .. } => vio_uso = true,
                EventoAgente::FinTurno {
                    razon,
                    mensaje_error,
                } => {
                    assert_eq!(razon, RazonFinTurno::Completado);
                    assert!(mensaje_error.is_none());
                    vio_fin = true;
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(texto, "listo");
        assert!(vio_uso && vio_fin);
        assert!(!sesion.turno_activo());

        let term = con_limite(sesion.cerrar()).await.expect("cerrar");
        assert!(term.exito());
        assert!(sesion.terminacion_actual().is_some_and(|t| t.exito()));
    }
}

#[tokio::test]
async fn e2e_acp_aprobacion_permitir_y_denegar() {
    // OpenCode allow (id numérico).
    let mut oc_allow = con_limite(SesionAgente::iniciar(config_acp_reproducir(
        AgenteAcp::OpenCode,
        "opencode-allow.log",
    )))
    .await
    .expect("iniciar oc allow");
    let _ = con_limite(oc_allow.siguiente_evento())
        .await
        .expect("SesionLista");
    con_limite(oc_allow.enviar_mensaje("crea allow.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_permiso = false;
    let mut vio_fin = false;
    while let Some(ev) = con_limite(oc_allow.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAgente::SolicitudAprobacion {
                id,
                herramienta,
                opciones,
                ..
            } => {
                assert_eq!(herramienta, "write");
                assert!(opciones.permitir_una_vez && opciones.permitir_siempre && opciones.denegar);
                vio_permiso = true;
                con_limite(oc_allow.responder_aprobacion(&id, DecisionAgente::Permitir))
                    .await
                    .expect("permitir");
            }
            EventoAgente::FinTurno {
                razon: RazonFinTurno::Completado,
                ..
            } => {
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_permiso && vio_fin);
    assert!(con_limite(oc_allow.cerrar()).await.expect("cerrar").exito());

    // OpenCode deny -> FinTurno Cancelado.
    let mut oc_deny = con_limite(SesionAgente::iniciar(config_acp_reproducir(
        AgenteAcp::OpenCode,
        "opencode-deny.log",
    )))
    .await
    .expect("iniciar oc deny");
    let _ = con_limite(oc_deny.siguiente_evento())
        .await
        .expect("SesionLista");
    con_limite(oc_deny.enviar_mensaje("crea deny.txt", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_cancelado = false;
    while let Some(ev) = con_limite(oc_deny.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAgente::SolicitudAprobacion { id, .. } => {
                con_limite(
                    oc_deny.responder_aprobacion(&id, DecisionAgente::Denegar { mensaje: None }),
                )
                .await
                .expect("denegar");
            }
            EventoAgente::FinTurno {
                razon: RazonFinTurno::Cancelado,
                ..
            } => {
                vio_cancelado = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_cancelado);
    assert!(con_limite(oc_deny.cerrar()).await.expect("cerrar").exito());

    // Antigravity allow (id texto) + PermitirSiempre no disponible + id de otro proveedor.
    let mut agy_allow = con_limite(SesionAgente::iniciar(config_acp_reproducir(
        AgenteAcp::Antigravity,
        "agy-cmdallow.log",
    )))
    .await
    .expect("iniciar agy allow");
    let _ = con_limite(agy_allow.siguiente_evento())
        .await
        .expect("SesionLista");
    con_limite(agy_allow.enviar_mensaje("ejecuta comando", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let id_otro_proveedor = id_aprobacion_claude_sintetico("req-claude-ajeno");
    let mut vio_permiso_agy = false;
    let mut vio_fin_agy = false;
    while let Some(ev) = con_limite(agy_allow.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAgente::SolicitudAprobacion { id, opciones, .. } => {
                assert!(
                    opciones.permitir_una_vez && !opciones.permitir_siempre && opciones.denegar
                );
                vio_permiso_agy = true;

                // PermitirSiempre falla con OpcionNoDisponible sin consumir la solicitud.
                assert!(matches!(
                    agy_allow
                        .responder_aprobacion(&id, DecisionAgente::PermitirSiempre)
                        .await,
                    Err(ErrorAgente::OpcionNoDisponible("permitir_siempre"))
                ));
                assert_eq!(agy_allow.aprobaciones_pendientes(), 1);

                // Un IdAprobacion de Claude es rechazado como desconocido.
                assert!(matches!(
                    agy_allow
                        .responder_aprobacion(&id_otro_proveedor, DecisionAgente::Permitir)
                        .await,
                    Err(ErrorAgente::AprobacionDesconocida(_))
                ));

                con_limite(agy_allow.responder_aprobacion(&id, DecisionAgente::Permitir))
                    .await
                    .expect("permitir agy");
                assert_eq!(agy_allow.aprobaciones_pendientes(), 0);

                // Doble respuesta rechazada.
                assert!(matches!(
                    agy_allow
                        .responder_aprobacion(&id, DecisionAgente::Permitir)
                        .await,
                    Err(ErrorAgente::AprobacionDesconocida(_))
                ));
            }
            EventoAgente::FinTurno {
                razon: RazonFinTurno::Completado,
                ..
            } => {
                vio_fin_agy = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_permiso_agy && vio_fin_agy);
    assert!(
        con_limite(agy_allow.cerrar())
            .await
            .expect("cerrar")
            .exito()
    );

    // Antigravity deny.
    let mut agy_deny = con_limite(SesionAgente::iniciar(config_acp_reproducir(
        AgenteAcp::Antigravity,
        "agy-cmddeny.log",
    )))
    .await
    .expect("iniciar agy deny");
    let _ = con_limite(agy_deny.siguiente_evento())
        .await
        .expect("SesionLista");
    con_limite(agy_deny.enviar_mensaje("ejecuta comando", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut vio_fallida_agy = false;
    let mut vio_fin_deny_agy = false;
    while let Some(ev) = con_limite(agy_deny.siguiente_evento())
        .await
        .expect("evento")
    {
        match ev {
            EventoAgente::SolicitudAprobacion { id, .. } => {
                con_limite(
                    agy_deny.responder_aprobacion(&id, DecisionAgente::Denegar { mensaje: None }),
                )
                .await
                .expect("denegar agy");
            }
            EventoAgente::HerramientaActualizada {
                estado: EstadoHerramienta::Fallida,
                ..
            } => vio_fallida_agy = true,
            EventoAgente::FinTurno {
                razon: RazonFinTurno::Completado,
                ..
            } => {
                vio_fin_deny_agy = true;
                break;
            }
            _ => {}
        }
    }
    assert!(vio_fallida_agy && vio_fin_deny_agy);
    assert!(con_limite(agy_deny.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_acp_interrupcion_turno() {
    for (agente, fixture) in [
        (AgenteAcp::OpenCode, "opencode-cancel.log"),
        (AgenteAcp::Antigravity, "agy-cancel.log"),
    ] {
        let mut sesion = con_limite(SesionAgente::iniciar(config_acp_reproducir(
            agente, fixture,
        )))
        .await
        .expect("iniciar cancel");
        let _ = con_limite(sesion.siguiente_evento())
            .await
            .expect("SesionLista");

        con_limite(sesion.enviar_mensaje("escribe un poema largo", ModoEnvio::Seguir))
            .await
            .expect("enviar");
        con_limite(sesion.interrumpir_turno())
            .await
            .expect("interrumpir");

        let mut vio_cancelado = false;
        while let Some(ev) = con_limite(sesion.siguiente_evento()).await.expect("evento") {
            if let EventoAgente::FinTurno {
                razon: RazonFinTurno::Cancelado,
                mensaje_error: None,
            } = ev
            {
                vio_cancelado = true;
                break;
            }
        }
        assert!(vio_cancelado, "faltó FinTurno::Cancelado en {fixture}");
        assert!(!sesion.turno_activo());
        assert!(con_limite(sesion.cerrar()).await.expect("cerrar").exito());
    }

    // Interrumpir con permisos pendientes limpia la tabla local y entrega Cancelado.
    let mut sesion_pend = con_limite(SesionAgente::iniciar(config_acp_modo(
        AgenteAcp::Antigravity,
        "cancelar_con_permiso_pendiente",
    )))
    .await
    .expect("iniciar con permisos pendientes");
    let _ = con_limite(sesion_pend.siguiente_evento())
        .await
        .expect("SesionLista");
    con_limite(sesion_pend.enviar_mensaje("ejecuta acciones", ModoEnvio::Seguir))
        .await
        .expect("enviar");

    let mut ids = Vec::new();
    for _ in 0..2 {
        match con_limite(sesion_pend.siguiente_evento())
            .await
            .expect("evento")
            .expect("solicitud")
        {
            EventoAgente::SolicitudAprobacion { id, .. } => ids.push(id),
            otro => panic!("esperaba SolicitudAprobacion, llegó {otro:?}"),
        }
    }
    assert_eq!(sesion_pend.aprobaciones_pendientes(), 2);

    con_limite(sesion_pend.interrumpir_turno())
        .await
        .expect("interrumpir");
    assert_eq!(sesion_pend.aprobaciones_pendientes(), 0);

    let fin = con_limite(sesion_pend.siguiente_evento())
        .await
        .expect("evento fin")
        .expect("FinTurno");
    assert_eq!(
        fin,
        EventoAgente::FinTurno {
            razon: RazonFinTurno::Cancelado,
            mensaje_error: None,
        }
    );

    // Los IDs previos ya no son válidos tras interrumpir.
    for id in &ids {
        assert!(matches!(
            sesion_pend
                .responder_aprobacion(id, DecisionAgente::Permitir)
                .await,
            Err(ErrorAgente::AprobacionDesconocida(_))
        ));
    }
    assert!(
        con_limite(sesion_pend.cerrar())
            .await
            .expect("cerrar")
            .exito()
    );
}

#[tokio::test]
async fn e2e_solicitudes_rechazadas_no_se_emiten_como_pendientes() {
    // Claude: solicitud fuera de turno.
    let mut cfg = ConfigClaude {
        programa: OsString::from(BIN_CLAUDE),
        ..ConfigClaude::default()
    };
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("aprobacion_fuera_de_turno"),
    ));
    let mut sesion = con_limite(SesionAgente::iniciar(ConfigAgente::Claude(cfg)))
        .await
        .expect("iniciar claude");
    match con_limite(sesion.siguiente_evento()).await.expect("evento") {
        Some(EventoAgente::AprobacionRechazada {
            herramienta,
            motivo,
            ..
        }) => {
            assert_eq!(herramienta, "Write");
            assert!(motivo.contains("fuera de turno"), "{motivo}");
        }
        otro => panic!("se esperaba AprobacionRechazada, llegó {otro:?}"),
    }
    assert_eq!(sesion.aprobaciones_pendientes(), 0);
    let _ = con_limite(sesion.cancelar()).await;

    // ACP: solicitud fuera de turno y solicitud de otra sesión.
    let mut sesion = con_limite(SesionAgente::iniciar(config_acp_modo(
        AgenteAcp::Antigravity,
        "permiso_invalido",
    )))
    .await
    .expect("iniciar acp");
    let mut rechazadas = 0;
    let mut enviado = false;
    loop {
        let ev = con_limite(sesion.siguiente_evento())
            .await
            .expect("evento")
            .expect("la sesión sigue abierta");
        match ev {
            EventoAgente::SesionLista { .. } | EventoAgente::Uso { .. } => {}
            EventoAgente::AprobacionRechazada { .. } => {
                rechazadas += 1;
                assert_eq!(sesion.aprobaciones_pendientes(), 0);
                if !enviado {
                    enviado = true;
                    con_limite(sesion.enviar_mensaje("hola", ModoEnvio::Seguir))
                        .await
                        .expect("enviar");
                }
            }
            EventoAgente::FinTurno { razon, .. } => {
                assert_eq!(razon, RazonFinTurno::Completado);
                break;
            }
            otro => panic!("evento inesperado: {otro:?}"),
        }
    }
    assert_eq!(rechazadas, 2);
    let _ = con_limite(sesion.cerrar()).await;
}

// ---------- lecturas de cuota ----------

fn cuotas(eventos: &[EventoAgente]) -> Vec<&LecturaCuota> {
    eventos
        .iter()
        .filter_map(|e| match e {
            EventoAgente::Cuota(l) => Some(l),
            _ => None,
        })
        .collect()
}

fn traducir_linea_claude(linea: &serde_json::Value) -> Vec<EventoAgente> {
    let ev = claude::decodificar_str(&linea.to_string()).expect("decodificar línea Claude");
    TraductorClaude::new().traducir(ev)
}

fn limite_claude(info: serde_json::Value) -> Vec<EventoAgente> {
    traducir_linea_claude(&json!({
        "type": "rate_limit_event",
        "rate_limit_info": info,
        "session_id": "00000000-0000-4000-8000-000000000003"
    }))
}

fn actualizacion_acp(update: serde_json::Value) -> Vec<EventoAgente> {
    let linea = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": "ses_000000000000000000000001", "update": update}
    });
    match acp::decodificar_str(&linea.to_string()).expect("decodificar línea ACP") {
        MensajeRpc::ActualizacionSesion(act) => traducir_acp(EventoAcp::Actualizacion(act)),
        otro => panic!("se esperaba session/update, llegó {otro:?}"),
    }
}

fn error_turno_acp(
    codigo: i64,
    mensaje: &str,
    datos: Option<serde_json::Value>,
) -> Vec<EventoAgente> {
    traducir_acp(EventoAcp::ErrorTurno(ErrorRpc {
        codigo,
        mensaje: mensaje.to_owned(),
        datos,
    }))
}

#[test]
fn traducir_claude_rate_limit_normaliza_porcentaje_ventana_y_reinicio_ms() {
    let eventos = limite_claude(json!({
        "status": "allowed_warning",
        "resetsAt": 1_796_400_000_i64,
        "rateLimitType": "seven_day",
        "utilization": 0.88,
        "isUsingOverage": false
    }));
    assert_eq!(eventos.len(), 2);
    assert!(matches!(eventos[0], EventoAgente::LimiteTasa(_)));
    assert_eq!(
        eventos[1],
        EventoAgente::Cuota(LecturaCuota {
            usado_pct: Some(88),
            ventana: Some("seven_day".to_owned()),
            reinicio_ms: Some(1_796_400_000_000),
            reintentar_en_ms: None,
            agotada: false,
            costo_usd: None,
        })
    );

    // La captura saneada también produce la lectura tras el límite de tasa.
    let simple = traducir_log_claude("simple.ndjson");
    let pos_limite = simple
        .iter()
        .position(|e| matches!(e, EventoAgente::LimiteTasa(_)))
        .expect("LimiteTasa");
    assert!(matches!(
        &simple[pos_limite + 1],
        EventoAgente::Cuota(l) if l.usado_pct == Some(88)
    ));
    // El costo del resultado llega como lectura parcial antes de FinTurno.
    let n = simple.len();
    assert!(matches!(
        &simple[n - 2],
        EventoAgente::Cuota(l) if l.usado_pct.is_none() && !l.agotada && l.costo_usd.is_some_and(|c| c > 0.0)
    ));
    assert!(matches!(simple[n - 1], EventoAgente::FinTurno { .. }));
}

#[test]
fn traducir_claude_rate_limit_respaldo_unified_windows_y_rejected() {
    let eventos = limite_claude(json!({
        "unifiedWindows": {
            "five_hour": {"utilization": 0.31, "resetsAt": 1_796_377_800_i64, "status": "allowed"},
            "seven_day": {"utilization": 0.64, "resetsAt": 1_796_400_000_i64, "status": "allowed"}
        }
    }));
    let l = cuotas(&eventos);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].usado_pct, Some(64));
    assert_eq!(l[0].ventana.as_deref(), Some("seven_day"));
    assert_eq!(l[0].reinicio_ms, Some(1_796_400_000_000));
    assert!(!l[0].agotada);

    // Una ventana rechazada tiene prioridad aunque su uso sea menor.
    let eventos = limite_claude(json!({
        "unifiedWindows": {
            "five_hour": {"utilization": 0.5, "resetsAt": 1_796_377_800_i64, "status": "rejected"},
            "seven_day": {"utilization": 0.7, "status": "allowed"}
        }
    }));
    let l = cuotas(&eventos);
    assert_eq!(l[0].ventana.as_deref(), Some("five_hour"));
    assert!(l[0].agotada);

    let eventos = limite_claude(json!({
        "status": "rejected",
        "rateLimitType": "five_hour",
        "resetsAt": 1_796_377_800_000_i64
    }));
    let l = cuotas(&eventos);
    assert!(l[0].agotada);
    assert_eq!(l[0].reinicio_ms, Some(1_796_377_800_000));

    let eventos = limite_claude(json!({
        "status": "allowed",
        "rateLimitType": "five_hour",
        "utilization": 1.0,
        "isUsingOverage": true
    }));
    let l = cuotas(&eventos);
    assert_eq!(l[0].usado_pct, Some(100));
    assert!(!l[0].agotada);

    let eventos = limite_claude(json!({
        "status": "allowed",
        "rateLimitType": "five_hour",
        "utilization": 1.0,
        "isUsingOverage": false
    }));
    assert!(cuotas(&eventos)[0].agotada);
}

#[test]
fn traducir_claude_error_cuota_agotada_emite_cuota_antes_de_fin_turno() {
    let eventos = traducir_linea_claude(&json!({
        "type": "result",
        "subtype": "success",
        "is_error": true,
        "result": "Rate limit exceeded, resets at 2026-12-05T18:00:00Z",
        "session_id": "00000000-0000-4000-8000-000000000003"
    }));
    let n = eventos.len();
    assert!(n >= 2);
    match &eventos[n - 2] {
        EventoAgente::Cuota(l) => {
            assert!(l.agotada);
            assert_eq!(l.reinicio_ms, Some(1_796_493_600_000));
            assert_eq!(l.usado_pct, None);
        }
        otro => panic!("se esperaba Cuota, llegó {otro:?}"),
    }
    assert!(matches!(
        &eventos[n - 1],
        EventoAgente::FinTurno {
            razon: RazonFinTurno::Error,
            ..
        }
    ));

    // Un error genérico no se interpreta como cuota agotada.
    let eventos = traducir_linea_claude(&json!({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": true,
        "errors": ["permiso denegado para Bash"],
        "session_id": "00000000-0000-4000-8000-000000000003"
    }));
    assert!(cuotas(&eventos).is_empty());
}

#[test]
fn traducir_acp_usage_update_calcula_porcentaje_y_conserva_costo_usd() {
    let eventos = actualizacion_acp(json!({
        "sessionUpdate": "usage_update",
        "used": 850_000,
        "size": 1_000_000,
        "cost": {"amount": 0.42, "currency": "USD"}
    }));
    assert_eq!(eventos.len(), 2);
    assert!(matches!(
        eventos[0],
        EventoAgente::Uso {
            tokens_total: Some(850_000),
            ..
        }
    ));
    assert_eq!(
        eventos[1],
        EventoAgente::Cuota(LecturaCuota {
            usado_pct: Some(85),
            ventana: Some("contexto".to_owned()),
            reinicio_ms: None,
            reintentar_en_ms: None,
            agotada: false,
            costo_usd: Some(0.42),
        })
    );

    let eventos = actualizacion_acp(json!({
        "sessionUpdate": "usage_update",
        "used": 500,
        "size": 1_000,
        "cost": {"amount": 3.0, "currency": "EUR"}
    }));
    let l = cuotas(&eventos);
    assert_eq!(l[0].usado_pct, Some(50));
    assert_eq!(l[0].costo_usd, None);

    let eventos = actualizacion_acp(json!({
        "sessionUpdate": "usage_update",
        "used": 500,
        "size": 0,
        "cost": {"amount": 0.1, "currency": "usd"}
    }));
    let l = cuotas(&eventos);
    assert_eq!(l[0].usado_pct, None);
    assert_eq!(l[0].ventana, None);
    assert_eq!(l[0].costo_usd, Some(0.1));

    let eventos = actualizacion_acp(json!({"sessionUpdate": "usage_update", "used": 10}));
    assert!(cuotas(&eventos).is_empty());
    assert_eq!(eventos.len(), 1);

    // Las capturas de OpenCode y Antigravity producen lecturas de contexto.
    for nombre in ["opencode-simple.log", "agy-simple.log"] {
        let eventos = traducir_log_acp(nombre);
        for l in cuotas(&eventos) {
            assert!(!l.agotada);
            assert!(l.usado_pct.is_some_and(|p| p <= 100) || l.costo_usd.is_some());
        }
    }
}

#[test]
fn traducir_acp_error_turno_cuota_agotada_extrae_reinicio_absoluto_y_relativo() {
    let fin_al_final = |eventos: &[EventoAgente]| {
        assert!(matches!(
            eventos.last(),
            Some(EventoAgente::FinTurno {
                razon: RazonFinTurno::Error,
                ..
            })
        ));
    };

    let eventos = error_turno_acp(429, "Too Many Requests", None);
    assert_eq!(eventos.len(), 2);
    assert!(matches!(&eventos[0], EventoAgente::Cuota(l) if l.agotada));
    fin_al_final(&eventos);

    let eventos = error_turno_acp(
        -32603,
        "error interno",
        Some(json!({"code": "RESOURCE_EXHAUSTED", "retryAfter": 90})),
    );
    let l = cuotas(&eventos);
    assert_eq!(l.len(), 1);
    assert!(l[0].agotada);
    assert_eq!(l[0].reintentar_en_ms, Some(90_000));
    assert!(matches!(eventos[0], EventoAgente::Cuota(_)));
    fin_al_final(&eventos);

    let eventos = error_turno_acp(-32603, "quota exceeded, try again in 15m", None);
    let l = cuotas(&eventos);
    assert_eq!(l[0].reintentar_en_ms, Some(900_000));
    fin_al_final(&eventos);

    let eventos = error_turno_acp(
        -32603,
        "fallo del proveedor",
        Some(
            json!({"error": {"status": "RESOURCE_EXHAUSTED", "details": [{"resetTime": "2026-12-05T18:00:00Z"}]}}),
        ),
    );
    let l = cuotas(&eventos);
    assert_eq!(l[0].reinicio_ms, Some(1_796_493_600_000));

    let eventos = error_turno_acp(
        -32603,
        "límite",
        Some(json!({"status": 429, "resets_at": 1_796_400_000_i64, "retry_after_seconds": "30"})),
    );
    let l = cuotas(&eventos);
    assert_eq!(l[0].reinicio_ms, Some(1_796_400_000_000));
    assert_eq!(l[0].reintentar_en_ms, Some(30_000));

    // Errores genéricos no emiten cuota.
    let eventos = error_turno_acp(-32001, "fallo de turno", None);
    assert!(cuotas(&eventos).is_empty());
    assert_eq!(eventos.len(), 1);
    for texto in [
        "permiso denegado",
        "max_tokens alcanzado",
        "stop_reason: max_tokens",
    ] {
        assert!(
            detectar_cuota_agotada(Some(-32001), texto, None).is_none(),
            "{texto}"
        );
    }
    assert!(
        detectar_cuota_agotada(None, "error", Some(&json!({"code": "invalid_request"}))).is_none()
    );

    let l = detectar_cuota_agotada(None, "You've hit your limit · retry in 30 seconds", None)
        .expect("cuota agotada");
    assert_eq!(l.reintentar_en_ms, Some(30_000));
    let l = detectar_cuota_agotada(None, "usage limit, resets in 2h", None).expect("agotada");
    assert_eq!(l.reintentar_en_ms, Some(7_200_000));
    let l = detectar_cuota_agotada(None, "Rate limit; retry after 45s", None).expect("agotada");
    assert_eq!(l.reintentar_en_ms, Some(45_000));
    let l = detectar_cuota_agotada(None, "cuota agotada hasta 2026-12-05T20:00:00+02:00", None)
        .expect("agotada");
    assert_eq!(l.reinicio_ms, Some(1_796_493_600_000));
}

#[test]
fn texto_de_asistente_y_herramientas_no_dispara_cuota_agotada() {
    const TEXTO: &str = "HTTP 429 rate limit exceeded";
    let mut eventos = traducir_linea_claude(&json!({
        "type": "assistant",
        "message": {
            "id": "msg_000000000000000000000001",
            "role": "assistant",
            "content": [
                {"type": "text", "text": TEXTO},
                {"type": "thinking", "thinking": TEXTO, "signature": "firma"}
            ]
        },
        "session_id": "00000000-0000-4000-8000-000000000003"
    }));
    eventos.extend(traducir_linea_claude(&json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_000000000000000000000001",
                "content": TEXTO,
                "is_error": true
            }]
        },
        "session_id": "00000000-0000-4000-8000-000000000003"
    })));
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, EventoAgente::MensajeCompleto { .. }))
    );
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, EventoAgente::HerramientaActualizada { .. }))
    );
    eventos.extend(actualizacion_acp(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": TEXTO}
    })));
    eventos.extend(actualizacion_acp(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_000000000000000000000001",
        "status": "failed",
        "content": [{"type": "content", "content": {"type": "text", "text": TEXTO}}]
    })));
    assert!(!eventos.is_empty());
    assert!(cuotas(&eventos).is_empty(), "{eventos:?}");

    // Un resultado exitoso cuyo texto menciona un límite tampoco es agotamiento.
    let eventos = traducir_linea_claude(&json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": TEXTO,
        "session_id": "00000000-0000-4000-8000-000000000003"
    }));
    assert!(cuotas(&eventos).iter().all(|l| !l.agotada));
}

#[test]
fn ventana_con_caracteres_de_control_o_muy_larga_se_sanea() {
    let eventos = limite_claude(json!({
        "rateLimitType": "seven\u{202E}_day\u{1b}[31m\u{200B}",
        "utilization": 0.5
    }));
    let ventana = cuotas(&eventos)[0].ventana.clone().expect("ventana");
    assert!(
        !ventana
            .chars()
            .any(|c| c.is_control() || c == '\u{202E}' || c == '\u{200B}')
    );
    assert!(ventana.starts_with("seven_day"));

    let larga = "ñ".repeat(100);
    let eventos = limite_claude(json!({"rateLimitType": larga, "utilization": 0.5}));
    let ventana = cuotas(&eventos)[0].ventana.clone().expect("ventana");
    assert!(ventana.len() <= 64);
    assert!(ventana.chars().all(|c| c == 'ñ'));

    let eventos = limite_claude(json!({"rateLimitType": "\u{1b}\u{202E}", "utilization": 0.5}));
    assert_eq!(cuotas(&eventos)[0].ventana, None);
}
