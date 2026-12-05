//! Binario auxiliar para tests de integración del adaptador ACP.
//!
//! Se controla mediante la variable de entorno `AETHER_PRUEBA_MODO`:
//! - `reproducir`: valida el subcomando `acp`, lee `AETHER_PRUEBA_FIXTURE`,
//!   comprueba las líneas `<< ` recibidas por stdin y emite las líneas `>> ` por stdout.
//!   Si `AETHER_PRUEBA_SEGUIMIENTO=1`, tras el primer turno espera un segundo
//!   `session/prompt` por stdin y responde con un fragmento y `end_turn`.
//! - `eco_args`: completa handshake, emite los argumentos y `cwd` y espera EOF.
//! - `eco_env`: completa handshake, emite las variables listadas en `AETHER_PRUEBA_VARS`.
//! - `terco`: completa handshake, lee un turno, emite un fragmento y duerme.
//! - `crudo_y_desconocido`: emite una línea no JSON, notificaciones desconocidas y `end_turn`.
//! - `peticion_desconocida`: envía `fs/read_text_file` (id numérico) y `terminal/create`
//!   (id texto), verifica respuestas JSON-RPC `-32601` con id preservado y cierra turno.
//! - `cancelar_con_permiso_pendiente`: emite dos permisos pendientes (id numérico y texto),
//!   espera `session/cancel` y respuestas `outcome: "cancelled"` y cierra turno `cancelled`.
//! - `respuesta_id_desconocido`: emite una respuesta JSON-RPC con un id nunca solicitado.
//! - `tormenta_aprobaciones`: emite `AETHER_PRUEBA_CANTIDAD` solicitudes de permiso.
//! - `aprobacion_enorme`: emite una solicitud de permiso con entrada > 1 MiB y comprueba
//!   el resultado recibido.
//! - `error_handshake`: responde con error JSON-RPC en `initialize` o `session/new` y duerme.
//! - `error_turno`: responde a `session/prompt` con un error JSON-RPC.
//! - `resultado_invalido`: responde a `session/prompt` con un `result` sin `stopReason`.
//! - `permiso_invalido`: emite permisos fuera de turno y de otra sesión y exige `cancelled`.
//! - `version_distinta`: responde a `initialize` con una versión de protocolo distinta.
//! - `handshake_enorme`: emite más de 4 MiB de notificaciones durante el handshake.
//! - `silencio_handshake`: lee `initialize` y no responde, manteniendo stdout abierto.
//! - `respuesta_ambigua`: responde a `session/prompt` con `result` y `error` a la vez.
//! - `tormenta_y_otra_sesion`: emite el máximo de permisos pendientes y luego uno de
//!   otra sesión que debe recibir `cancelled`.
//! - `tormenta_excedida`: emite el máximo de permisos pendientes y uno más de la misma
//!   sesión, que debe recibir `cancelled`.
//! - `tormenta_excedida_y_salir`: emite el máximo de permisos pendientes y uno más de la
//!   misma sesión y sale sin leer la respuesta.
//! - `stderr_sucio`: completa handshake, escribe en stderr texto con secuencias de terminal
//!   y caracteres de control o bidi, y espera EOF.
//! - `result_y_salir`: responde a `session/prompt` con `end_turn` y sale de inmediato.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};

const SESSION_ID_BASE: &str = "ses_000000000000000000000099";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    validar_args(&args);

    let modo = std::env::var("AETHER_PRUEBA_MODO").unwrap_or_default();
    let stdin = io::stdin();
    let mut lector = stdin.lock();
    let mut salida = io::stdout().lock();

    match modo.as_str() {
        "eco_args" => {
            let session_cwd = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "prueba/args",
                    "params": {
                        "args": args,
                        "cwd": cwd,
                        "sessionCwd": session_cwd
                    }
                }),
            );
            esperar_eof(&mut lector);
        }
        "eco_env" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let nombres = std::env::var("AETHER_PRUEBA_VARS").unwrap_or_default();
            let mut mapa = serde_json::Map::new();
            for nombre in nombres.split(',').filter(|s| !s.is_empty()) {
                let val = match std::env::var(nombre) {
                    Ok(v) => Value::String(v),
                    Err(_) => Value::Null,
                };
                mapa.insert(nombre.to_string(), val);
            }
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "prueba/env",
                    "params": {"vars": mapa}
                }),
            );
            esperar_eof(&mut lector);
        }
        "terco" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let _ = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "en curso"}
                        }
                    }
                }),
            );
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        "crudo_y_desconocido" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            let _ = writeln!(salida, "advertencia no json en stdout");
            let _ = salida.flush();
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "agente/futuro",
                    "params": {"dato": 42}
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "update": {
                            "sessionUpdate": "actualizacion_futura",
                            "extra": true
                        }
                    }
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "result": {"stopReason": "end_turn"}
                }),
            );
        }
        "peticion_desconocida" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);

            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 77,
                    "method": "fs/read_text_file",
                    "params": {"path": "C:/proyecto/a.txt"}
                }),
            );
            let resp_num = leer_linea_json(&mut lector);
            if resp_num.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || resp_num.get("id") != Some(&json!(77))
                || resp_num.pointer("/error/code").and_then(Value::as_i64) != Some(-32601)
            {
                eprintln!("respuesta -32601 numérica inválida: {resp_num}");
                std::process::exit(3);
            }

            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": "term-1",
                    "method": "terminal/create",
                    "params": {"command": "whoami"}
                }),
            );
            let resp_txt = leer_linea_json(&mut lector);
            if resp_txt.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || resp_txt.get("id") != Some(&json!("term-1"))
                || resp_txt.pointer("/error/code").and_then(Value::as_i64) != Some(-32601)
            {
                eprintln!("respuesta -32601 texto inválida: {resp_txt}");
                std::process::exit(3);
            }

            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "rechazadas-ok"}
                        }
                    }
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "result": {"stopReason": "end_turn"}
                }),
            );
            esperar_eof(&mut lector);
        }
        "cancelar_con_permiso_pendiente" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);

            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 0,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "toolCall": {
                            "toolCallId": "call_pend_1",
                            "name": "write",
                            "title": "a.txt",
                            "kind": "edit",
                            "status": "pending"
                        },
                        "options": [
                            {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
                        ]
                    }
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": "perm-2",
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "toolCall": {
                            "toolCallId": "call_pend_2",
                            "name": "run_command",
                            "title": "echo hola",
                            "kind": "execute",
                            "status": "pending"
                        },
                        "options": [
                            {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                            {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
                        ]
                    }
                }),
            );

            let cancel = leer_linea_json(&mut lector);
            if cancel.get("id").is_some()
                || cancel.get("method").and_then(Value::as_str) != Some("session/cancel")
                || cancel.pointer("/params/sessionId").and_then(Value::as_str)
                    != Some(SESSION_ID_BASE)
            {
                eprintln!("se esperaba notificación session/cancel, llegó: {cancel}");
                std::process::exit(3);
            }

            let mut cancelados = Vec::new();
            for _ in 0..2 {
                let resp = leer_linea_json(&mut lector);
                if resp.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                    || resp
                        .pointer("/result/outcome/outcome")
                        .and_then(Value::as_str)
                        != Some("cancelled")
                {
                    eprintln!("respuesta de permiso cancelado inválida: {resp}");
                    std::process::exit(3);
                }
                cancelados.push(resp.get("id").cloned().unwrap_or(Value::Null));
            }
            if cancelados != vec![json!(0), json!("perm-2")] {
                eprintln!("ids de permisos cancelados inesperados: {cancelados:?}");
                std::process::exit(3);
            }

            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "result": {"stopReason": "cancelled"}
                }),
            );
            esperar_eof(&mut lector);
        }
        "respuesta_id_desconocido" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let _ = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 999_999,
                    "result": {"stopReason": "end_turn"}
                }),
            );
            esperar_eof(&mut lector);
        }
        "tormenta_aprobaciones" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let _ = leer_prompt(&mut lector, SESSION_ID_BASE);
            let cantidad: usize = std::env::var("AETHER_PRUEBA_CANTIDAD")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(70);
            for i in 0..cantidad {
                escribir_json(
                    &mut salida,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": format!("perm-tormenta-{i}"),
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": SESSION_ID_BASE,
                            "toolCall": {
                                "toolCallId": format!("call_tormenta_{i}"),
                                "name": "write",
                                "title": "x.txt",
                                "kind": "edit",
                                "status": "pending",
                                "rawInput": {"path": "x.txt", "content": "x"}
                            },
                            "options": [
                                {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                                {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
                            ]
                        }
                    }),
                );
            }
            esperar_eof(&mut lector);
        }
        "aprobacion_enorme" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": "perm-enorme",
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "toolCall": {
                            "toolCallId": "call_enorme",
                            "name": "write",
                            "title": "grande.txt",
                            "kind": "edit",
                            "status": "pending",
                            "rawInput": {"path": "grande.txt", "content": "x".repeat(1024 * 1024 + 1)}
                        },
                        "options": [
                            {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
                        ]
                    }
                }),
            );
            let resp = leer_linea_json(&mut lector);
            if resp.get("id") != Some(&json!("perm-enorme")) {
                eprintln!("id inesperado en aprobacion_enorme: {resp}");
                std::process::exit(3);
            }
            let outcome = resp
                .pointer("/result/outcome/outcome")
                .and_then(Value::as_str)
                .unwrap_or("ninguno");
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": SESSION_ID_BASE,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": outcome}
                        }
                    }
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "result": {"stopReason": "end_turn"}
                }),
            );
            esperar_eof(&mut lector);
        }
        "error_handshake" => {
            let paso = std::env::var("AETHER_PRUEBA_PASO").unwrap_or_else(|_| "initialize".into());
            let id_init = leer_initialize(&mut lector);
            if paso == "initialize" {
                escribir_json(
                    &mut salida,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id_init,
                        "error": {"code": -32000, "message": "autenticación requerida"}
                    }),
                );
            } else {
                escribir_json(
                    &mut salida,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id_init,
                        "result": {
                            "protocolVersion": 1,
                            "agentCapabilities": {},
                            "agentInfo": {"name": "AgentePrueba", "version": "1.0.0"}
                        }
                    }),
                );
                let (id_new, _) = leer_session_new(&mut lector);
                escribir_json(
                    &mut salida,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id_new,
                        "error": {"code": -32000, "message": "sesión rechazada"}
                    }),
                );
            }
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        "error_turno" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "error": {"code": -32001, "message": "fallo de turno"}
                }),
            );
            esperar_eof(&mut lector);
        }
        "resultado_invalido" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({"jsonrpc": "2.0", "id": id_prompt, "result": {}}),
            );
            esperar_eof(&mut lector);
        }
        "permiso_invalido" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            // Fuera de turno.
            emitir_permiso(&mut salida, "p-sin-turno", SESSION_ID_BASE);
            exigir_cancelado(&mut lector, "p-sin-turno");
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            // Dentro del turno pero de otra sesión.
            emitir_permiso(&mut salida, "p-otra-sesion", "ses_otra");
            exigir_cancelado(&mut lector, "p-otra-sesion");
            escribir_json(
                &mut salida,
                &json!({"jsonrpc": "2.0", "id": id_prompt, "result": {"stopReason": "end_turn"}}),
            );
            esperar_eof(&mut lector);
        }
        "version_distinta" => {
            let id_init = leer_initialize(&mut lector);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_init,
                    "result": {"protocolVersion": 2, "agentCapabilities": {}}
                }),
            );
            esperar_eof(&mut lector);
        }
        "handshake_enorme" => {
            let id_init = leer_initialize(&mut lector);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_init,
                    "result": {"protocolVersion": 1, "agentCapabilities": {}}
                }),
            );
            let _ = leer_session_new(&mut lector);
            let relleno = "x".repeat(1024 * 1024);
            for _ in 0..5 {
                escribir_json(
                    &mut salida,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "agente/relleno",
                        "params": {"datos": relleno}
                    }),
                );
            }
            esperar_eof(&mut lector);
        }
        "result_y_salir" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "result": {"stopReason": "end_turn"}
                }),
            );
        }
        "respuesta_ambigua" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let (id_prompt, _) = leer_prompt(&mut lector, SESSION_ID_BASE);
            escribir_json(
                &mut salida,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id_prompt,
                    "result": {"stopReason": "end_turn"},
                    "error": {"code": -32000, "message": "ambigua"}
                }),
            );
            esperar_eof(&mut lector);
        }
        "tormenta_y_otra_sesion" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let _ = leer_prompt(&mut lector, SESSION_ID_BASE);
            for i in 0..64 {
                emitir_permiso(&mut salida, &format!("p-{i}"), SESSION_ID_BASE);
            }
            emitir_permiso(&mut salida, "p-otra-sesion", "ses_otra");
            exigir_cancelado(&mut lector, "p-otra-sesion");
            esperar_eof(&mut lector);
        }
        "tormenta_excedida" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let _ = leer_prompt(&mut lector, SESSION_ID_BASE);
            for i in 0..64 {
                emitir_permiso(&mut salida, &format!("p-{i}"), SESSION_ID_BASE);
            }
            emitir_permiso(&mut salida, "p-exceso", SESSION_ID_BASE);
            exigir_cancelado(&mut lector, "p-exceso");
            esperar_eof(&mut lector);
        }
        "tormenta_excedida_y_salir" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let _ = leer_prompt(&mut lector, SESSION_ID_BASE);
            for i in 0..64 {
                emitir_permiso(&mut salida, &format!("p-{i}"), SESSION_ID_BASE);
            }
            emitir_permiso(&mut salida, "p-exceso", SESSION_ID_BASE);
        }
        "stderr_sucio" => {
            let _ = completar_handshake(&mut lector, &mut salida, SESSION_ID_BASE);
            let mut err = io::stderr().lock();
            let _ = err.write_all(
                b"\x1b[31mrojo\x1b[0m\taviso\r\n\x07x\xe2\x80\xaey\n\x1b]0;titulo\x07fin\n",
            );
            let _ = err.flush();
            drop(err);
            esperar_eof(&mut lector);
        }
        "silencio_handshake" => {
            let _ = leer_initialize(&mut lector);
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        "reproducir" => {
            reproducir_fixture(&mut lector, &mut salida);
        }
        otro => {
            eprintln!("modo de prueba desconocido: {otro}");
            std::process::exit(2);
        }
    }
}

fn emitir_permiso(salida: &mut impl Write, id: &str, session_id: &str) {
    escribir_json(
        salida,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": "call_x", "name": "write", "kind": "edit"},
                "options": [
                    {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
                ]
            }
        }),
    );
}

fn exigir_cancelado(lector: &mut impl BufRead, id: &str) {
    let resp = leer_linea_json(lector);
    if resp.get("id") != Some(&json!(id))
        || resp
            .pointer("/result/outcome/outcome")
            .and_then(Value::as_str)
            != Some("cancelled")
    {
        eprintln!("se esperaba cancelled para {id}, llegó: {resp}");
        std::process::exit(3);
    }
}

fn validar_args(args: &[String]) {
    if args != ["acp"] {
        eprintln!("argumentos inesperados (se esperaba [\"acp\"]): {args:?}");
        std::process::exit(2);
    }
}

fn leer_linea_json(lector: &mut impl BufRead) -> Value {
    let mut linea = String::new();
    match lector.read_line(&mut linea) {
        Ok(0) => {
            eprintln!("stdin se cerró antes de recibir el mensaje esperado");
            std::process::exit(3);
        }
        Ok(_) => serde_json::from_str(linea.trim()).unwrap_or_else(|e| {
            eprintln!("JSON inválido en stdin ({e}): {linea}");
            std::process::exit(3);
        }),
        Err(e) => {
            eprintln!("error leyendo stdin: {e}");
            std::process::exit(3);
        }
    }
}

fn leer_initialize(lector: &mut impl BufRead) -> Value {
    let v = leer_linea_json(lector);
    let ok = v.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && v.get("method").and_then(Value::as_str) == Some("initialize")
        && v.pointer("/params/protocolVersion").and_then(Value::as_u64) == Some(1)
        && v.pointer("/params/clientCapabilities/fs/readTextFile")
            .and_then(Value::as_bool)
            == Some(false)
        && v.pointer("/params/clientCapabilities/fs/writeTextFile")
            .and_then(Value::as_bool)
            == Some(false)
        && v.pointer("/params/clientCapabilities/terminal")
            .and_then(Value::as_bool)
            == Some(false);
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    if !ok || !(id.is_i64() || id.is_string()) {
        eprintln!("initialize inválido: {v}");
        std::process::exit(3);
    }
    id
}

fn leer_session_new(lector: &mut impl BufRead) -> (Value, String) {
    let v = leer_linea_json(lector);
    let cwd = v
        .pointer("/params/cwd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mcp_ok = v
        .pointer("/params/mcpServers")
        .and_then(Value::as_array)
        .is_some();
    let ok = v.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && v.get("method").and_then(Value::as_str) == Some("session/new")
        && !cwd.trim().is_empty()
        && mcp_ok;
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    if !ok || !(id.is_i64() || id.is_string()) {
        eprintln!("session/new inválido: {v}");
        std::process::exit(3);
    }
    (id, cwd)
}

fn leer_prompt(lector: &mut impl BufRead, session_id_esperado: &str) -> (Value, String) {
    let v = leer_linea_json(lector);
    let sid = v
        .pointer("/params/sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tipo = v
        .pointer("/params/prompt/0/type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let texto = v
        .pointer("/params/prompt/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let ok = v.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && v.get("method").and_then(Value::as_str) == Some("session/prompt")
        && sid == session_id_esperado
        && tipo == "text"
        && !texto.trim().is_empty();
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    if !ok || !(id.is_i64() || id.is_string()) {
        eprintln!("session/prompt inválido: {v}");
        std::process::exit(3);
    }
    (id, texto)
}

fn completar_handshake(
    lector: &mut impl BufRead,
    salida: &mut impl Write,
    session_id: &str,
) -> String {
    let id_init = leer_initialize(lector);
    escribir_json(
        salida,
        &json!({
            "jsonrpc": "2.0",
            "id": id_init,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": {"image": true, "embeddedContext": true}
                },
                "agentInfo": {"name": "AgentePrueba", "version": "1.0.0"},
                "authMethods": []
            }
        }),
    );
    let (id_new, cwd) = leer_session_new(lector);
    escribir_json(
        salida,
        &json!({
            "jsonrpc": "2.0",
            "id": id_new,
            "result": {
                "sessionId": session_id,
                "configOptions": []
            }
        }),
    );
    cwd
}

fn clave_id(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn reproducir_fixture(lector: &mut impl BufRead, salida: &mut impl Write) {
    let ruta = std::env::var("AETHER_PRUEBA_FIXTURE").unwrap_or_else(|_| {
        eprintln!("falta AETHER_PRUEBA_FIXTURE");
        std::process::exit(2);
    });
    let texto = std::fs::read_to_string(&ruta).unwrap_or_else(|e| {
        eprintln!("no se pudo leer el fixture {ruta}: {e}");
        std::process::exit(2);
    });

    let mut mapa_ids: HashMap<String, Value> = HashMap::new();
    let mut session_id = String::new();

    for linea in texto.lines().filter(|l| !l.trim().is_empty()) {
        if linea.starts_with("## ") {
            continue;
        }
        if let Some(cuerpo) = linea.strip_prefix("<< ") {
            let esperado: Value = serde_json::from_str(cuerpo).expect("fixture << válido");
            validar_entrada_fixture(lector, &esperado, &session_id, &mut mapa_ids);
        } else if let Some(cuerpo) = linea.strip_prefix(">> ") {
            let mut evento: Value = serde_json::from_str(cuerpo).expect("fixture >> válido");
            if evento.get("method").is_none()
                && let Some(id_fijo) = evento.get("id").cloned()
                && let Some(id_real) = mapa_ids.get(&clave_id(&id_fijo))
            {
                evento["id"] = id_real.clone();
            }
            if let Some(sid) = evento.pointer("/result/sessionId").and_then(Value::as_str) {
                session_id = sid.to_string();
            }
            escribir_json(salida, &evento);
        }
    }

    if std::env::var("AETHER_PRUEBA_SEGUIMIENTO").as_deref() == Ok("1") {
        let (id_seg, texto_seg) = leer_prompt(lector, &session_id);
        let respuesta = format!("seguimiento: {texto_seg}");
        escribir_json(
            salida,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": respuesta}
                    }
                }
            }),
        );
        escribir_json(
            salida,
            &json!({
                "jsonrpc": "2.0",
                "id": id_seg,
                "result": {"stopReason": "end_turn"}
            }),
        );
    }

    exigir_eof(lector);
}

fn validar_entrada_fixture(
    lector: &mut impl BufRead,
    esperado: &Value,
    session_id: &str,
    mapa_ids: &mut HashMap<String, Value>,
) {
    match esperado.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            let id_real = leer_initialize(lector);
            if let Some(id_fijo) = esperado.get("id") {
                mapa_ids.insert(clave_id(id_fijo), id_real);
            }
        }
        Some("session/new") => {
            let (id_real, _) = leer_session_new(lector);
            if let Some(id_fijo) = esperado.get("id") {
                mapa_ids.insert(clave_id(id_fijo), id_real);
            }
        }
        Some("session/prompt") => {
            let (id_real, _) = leer_prompt(lector, session_id);
            if let Some(id_fijo) = esperado.get("id") {
                mapa_ids.insert(clave_id(id_fijo), id_real);
            }
        }
        Some("session/cancel") => {
            let recibido = leer_linea_json(lector);
            let ok = recibido.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && recibido.get("id").is_none()
                && recibido.get("method").and_then(Value::as_str) == Some("session/cancel")
                && recibido
                    .pointer("/params/sessionId")
                    .and_then(Value::as_str)
                    == Some(session_id);
            if !ok {
                eprintln!("session/cancel inesperado: {recibido}");
                std::process::exit(3);
            }
        }
        None => {
            // Respuesta del cliente a una petición del agente (`session/request_permission`).
            let recibido = leer_linea_json(lector);
            let ok = recibido.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && recibido.get("method").is_none()
                && recibido.get("id") == esperado.get("id")
                && recibido.pointer("/result/outcome") == esperado.pointer("/result/outcome");
            if !ok {
                eprintln!("respuesta de permiso inesperada: esperado {esperado}, llegó {recibido}");
                std::process::exit(3);
            }
        }
        Some(otro) => {
            eprintln!("método inesperado en fixture: {otro}");
            std::process::exit(2);
        }
    }
}

fn escribir_json(salida: &mut impl Write, v: &Value) {
    let s = serde_json::to_string(v).expect("serializar JSON");
    let _ = writeln!(salida, "{s}");
    let _ = salida.flush();
}

fn esperar_eof(lector: &mut impl BufRead) {
    let mut linea = String::new();
    loop {
        linea.clear();
        match lector.read_line(&mut linea) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// Acepta EOF pero falla si el cliente envía cualquier mensaje adicional.
fn exigir_eof(lector: &mut impl BufRead) {
    let mut linea = String::new();
    loop {
        linea.clear();
        match lector.read_line(&mut linea) {
            Ok(0) | Err(_) => break,
            Ok(_) if linea.trim().is_empty() => {}
            Ok(_) => {
                eprintln!(
                    "mensaje adicional tras el fin de la reproducción: {}",
                    linea.trim()
                );
                std::process::exit(3);
            }
        }
    }
}
