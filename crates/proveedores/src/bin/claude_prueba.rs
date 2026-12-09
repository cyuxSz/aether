//! Binario auxiliar para tests de integración del adaptador de Claude Code.
//!
//! Se controla mediante la variable de entorno `AETHER_PRUEBA_MODO`:
//! - `reproducir`: valida los flags obligatorios, lee `AETHER_PRUEBA_FIXTURE`,
//!   comprueba las líneas `<< ` recibidas por stdin y emite las líneas `>> ` por stdout.
//!   Si `AETHER_PRUEBA_SEGUIMIENTO=1`, tras el primer turno espera un segundo mensaje
//!   `user` por stdin y responde con un asistente y un resultado.
//!   Si `AETHER_PRUEBA_REGISTRO_ARGS` apunta a una ruta, agrega en ella una línea
//!   `{"args":[...]}` con los argumentos recibidos en cada invocación.
//! - `eco_args`: lee `initialize`, emite los argumentos recibidos y sale con 0.
//! - `eco_env`: lee `initialize`, emite los valores de `AETHER_PRUEBA_VARS` y sale con 0.
//! - `terco`: valida flags, lee `initialize` y `user`, emite `system/init` y duerme.
//!   Si `AETHER_PRUEBA_LATIDO` apunta a una ruta, antes lanza un nieto (`latido`).
//! - `latido`: agrega un byte a `AETHER_PRUEBA_LATIDO` cada 50 ms, para siempre.
//! - `crudo_y_desconocido`: emite una línea no JSON, eventos desconocidos y un `result`.
//! - `result_y_salir`: lee `initialize` y `user`, emite un `result` y sale de inmediato.
//! - `aprobacion_enorme`: emite un `can_use_tool` con entrada de más de 1 MiB, espera
//!   el `control_response` y emite un `result` cuyo texto es el `behavior` recibido.
//! - `tormenta_aprobaciones`: emite `AETHER_PRUEBA_CANTIDAD` solicitudes `can_use_tool`.
//!   Si `AETHER_PRUEBA_ESPERA_DENY` es un `request_id`, lee una respuesta, comprueba que
//!   deniega ese identificador y emite un `result` con texto `<behavior>:<request_id>`.
//! - `aprobacion_fuera_de_turno`: tras `initialize` y sin mensaje de usuario emite un
//!   `can_use_tool` (`req-fuera`), lee la respuesta y la informa en un evento
//!   `prueba_respuesta` con `request_id` y `behavior`.
//! - `aprobaciones_e_interrupcion`: tras `user` emite `req-a` y `req-b`, lee tres
//!   mensajes (la interrupción y una respuesta por solicitud), emite `req-tarde`, lee
//!   su respuesta y lo informa todo en un evento `prueba_respuestas` antes de un
//!   `result` de error.
//! - `texto_parcial_enorme`: tras `user` emite `AETHER_PRUEBA_CANTIDAD` deltas de texto
//!   de 1 MiB cada uno y un `result` de éxito.
//! - `result_enorme`: lee `initialize` y `user`, emite una línea de 17 MiB y espera EOF.
//! - `stderr_sucio`: lee `initialize`, escribe en stderr texto con secuencias de terminal
//!   y caracteres de control o bidi, y espera EOF.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};

const FLAGS_OBLIGATORIOS: &[&str] = &[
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
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let modo = std::env::var("AETHER_PRUEBA_MODO").unwrap_or_default();
    let stdin = io::stdin();
    let mut lector = stdin.lock();
    let mut salida = io::stdout().lock();

    match modo.as_str() {
        "eco_args" => {
            let _ = leer_initialize(&mut lector);
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            escribir_json(
                &mut salida,
                &json!({"type": "prueba_args", "args": args, "cwd": cwd}),
            );
        }
        "eco_env" => {
            let _ = leer_initialize(&mut lector);
            let nombres = std::env::var("AETHER_PRUEBA_VARS").unwrap_or_default();
            let mut mapa = serde_json::Map::new();
            for nombre in nombres.split(',').filter(|s| !s.is_empty()) {
                let val = match std::env::var(nombre) {
                    Ok(v) => Value::String(v),
                    Err(_) => Value::Null,
                };
                mapa.insert(nombre.to_string(), val);
            }
            escribir_json(&mut salida, &json!({"type": "prueba_env", "vars": mapa}));
        }
        "terco" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            escribir_json(
                &mut salida,
                &json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": "00000000-0000-4000-8000-000000000099",
                    "cwd": "C:\\repo",
                    "model": "claude-haiku-5-5",
                    "permissionMode": "default",
                    "claude_code_version": "2.1.336",
                    "tools": ["Read"]
                }),
            );
            if std::env::var_os("AETHER_PRUEBA_LATIDO").is_some() {
                let exe = std::env::current_exe().expect("ruta del ejecutable");
                // El nieto debe sobrevivir al padre sin que este lo espere.
                #[allow(clippy::zombie_processes)]
                let _nieto = std::process::Command::new(exe)
                    .env("AETHER_PRUEBA_MODO", "latido")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .expect("lanzar nieto");
            }
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        "latido" => {
            let ruta = std::env::var_os("AETHER_PRUEBA_LATIDO").expect("AETHER_PRUEBA_LATIDO");
            loop {
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&ruta)
                {
                    let _ = f.write_all(b".");
                }
                sleep(Duration::from_millis(50));
            }
        }
        "crudo_y_desconocido" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            let _ = writeln!(salida, "advertencia no json en stdout");
            let _ = salida.flush();
            escribir_json(&mut salida, &json!({"type": "evento_futuro", "dato": 42}));
            escribir_json(
                &mut salida,
                &json!({
                    "type": "system",
                    "subtype": "subtipo_futuro",
                    "session_id": "00000000-0000-4000-8000-000000000001"
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": "ok",
                    "session_id": "00000000-0000-4000-8000-000000000001"
                }),
            );
        }
        "result_y_salir" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            escribir_json(
                &mut salida,
                &json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": "ok",
                    "session_id": "00000000-0000-4000-8000-000000000001"
                }),
            );
        }
        "aprobacion_enorme" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            escribir_json(
                &mut salida,
                &json!({
                    "type": "control_request",
                    "request_id": "req-enorme",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Write",
                        "input": {"file_path": "x.txt", "content": "x".repeat(1024 * 1024 + 1)}
                    }
                }),
            );
            let respuesta = leer_linea_json(&mut lector);
            let es_la_respuesta = respuesta.get("type").and_then(Value::as_str)
                == Some("control_response")
                && respuesta
                    .pointer("/response/subtype")
                    .and_then(Value::as_str)
                    == Some("success")
                && respuesta
                    .pointer("/response/request_id")
                    .and_then(Value::as_str)
                    == Some("req-enorme");
            let comportamiento = if es_la_respuesta {
                respuesta
                    .pointer("/response/response/behavior")
                    .and_then(Value::as_str)
                    .unwrap_or("ninguno")
            } else {
                "otra_respuesta"
            };
            escribir_json(
                &mut salida,
                &json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": comportamiento,
                    "session_id": "00000000-0000-4000-8000-000000000001"
                }),
            );
            esperar_eof(&mut lector);
        }
        "tormenta_aprobaciones" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            let cantidad: usize = std::env::var("AETHER_PRUEBA_CANTIDAD")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(70);
            for i in 0..cantidad {
                escribir_json(
                    &mut salida,
                    &json!({
                        "type": "control_request",
                        "request_id": format!("req-tormenta-{i}"),
                        "request": {
                            "subtype": "can_use_tool",
                            "tool_name": "Write",
                            "input": {"file_path": "C:\\repo\\x.txt", "content": "x"}
                        }
                    }),
                );
            }
            if let Ok(esperado) = std::env::var("AETHER_PRUEBA_ESPERA_DENY") {
                let respuesta = leer_linea_json(&mut lector);
                let rid = respuesta
                    .pointer("/response/request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let comportamiento = respuesta
                    .pointer("/response/response/behavior")
                    .and_then(Value::as_str)
                    .unwrap_or("ninguno");
                let texto = if rid == esperado {
                    format!("{comportamiento}:{rid}")
                } else {
                    format!("inesperado:{rid}")
                };
                escribir_json(
                    &mut salida,
                    &json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "result": texto,
                        "session_id": "00000000-0000-4000-8000-000000000001"
                    }),
                );
            }
            esperar_eof(&mut lector);
        }
        "aprobacion_fuera_de_turno" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            emitir_can_use_tool(&mut salida, "req-fuera");
            let respuesta = leer_linea_json(&mut lector);
            escribir_json(
                &mut salida,
                &json!({
                    "type": "prueba_respuesta",
                    "request_id": respuesta.pointer("/response/request_id").cloned().unwrap_or(Value::Null),
                    "behavior": respuesta.pointer("/response/response/behavior").cloned().unwrap_or(Value::Null),
                }),
            );
            esperar_eof(&mut lector);
        }
        "aprobaciones_e_interrupcion" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            emitir_can_use_tool(&mut salida, "req-a");
            emitir_can_use_tool(&mut salida, "req-b");
            let mut interrumpido = false;
            let mut respuestas: Vec<String> = Vec::new();
            for _ in 0..3 {
                let v = leer_linea_json(&mut lector);
                match v.get("type").and_then(Value::as_str) {
                    Some("control_request")
                        if v.pointer("/request/subtype").and_then(Value::as_str)
                            == Some("interrupt") =>
                    {
                        interrumpido = true;
                    }
                    Some("control_response") => respuestas.push(resumen_respuesta(&v)),
                    _ => respuestas.push(format!("inesperado:{v}")),
                }
            }
            emitir_can_use_tool(&mut salida, "req-tarde");
            let tarde = resumen_respuesta(&leer_linea_json(&mut lector));
            respuestas.sort();
            escribir_json(
                &mut salida,
                &json!({
                    "type": "prueba_respuestas",
                    "interrumpido": interrumpido,
                    "respuestas": respuestas,
                    "tarde": tarde,
                }),
            );
            escribir_json(
                &mut salida,
                &json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "session_id": "00000000-0000-4000-8000-000000000001"
                }),
            );
            esperar_eof(&mut lector);
        }
        "texto_parcial_enorme" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            let cantidad: usize = std::env::var("AETHER_PRUEBA_CANTIDAD")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(9);
            let trozo = "x".repeat(1024 * 1024);
            for _ in 0..cantidad {
                escribir_json(
                    &mut salida,
                    &json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": {"type": "text_delta", "text": trozo}
                        },
                        "session_id": "00000000-0000-4000-8000-000000000001"
                    }),
                );
            }
            escribir_json(
                &mut salida,
                &json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": "ok",
                    "session_id": "00000000-0000-4000-8000-000000000001"
                }),
            );
            esperar_eof(&mut lector);
        }
        "result_enorme" => {
            validar_flags(&args);
            let _ = leer_initialize(&mut lector);
            let _ = leer_usuario(&mut lector);
            let relleno = "x".repeat(17 * 1024 * 1024);
            let _ = writeln!(
                salida,
                "{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"{relleno}\"}}"
            );
            let _ = salida.flush();
            esperar_eof(&mut lector);
        }
        "stderr_sucio" => {
            let _ = leer_initialize(&mut lector);
            let mut err = io::stderr().lock();
            let _ = err.write_all(
                b"\x1b[31mrojo\x1b[0m\taviso\r\n\x07x\xe2\x80\xaey\n\x1b]0;titulo\x07fin\n",
            );
            let _ = err.flush();
            drop(err);
            esperar_eof(&mut lector);
        }
        "reproducir" => {
            registrar_args(&args);
            validar_flags(&args);
            reproducir_fixture(&mut lector, &mut salida);
        }
        otro => {
            eprintln!("modo de prueba desconocido: {otro}");
            std::process::exit(2);
        }
    }
}

fn registrar_args(args: &[String]) {
    let Some(ruta) = std::env::var_os("AETHER_PRUEBA_REGISTRO_ARGS") else {
        return;
    };
    let mut archivo = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ruta)
        .expect("abrir registro de argumentos");
    let linea = json!({ "args": args }).to_string();
    writeln!(archivo, "{linea}").expect("escribir registro de argumentos");
}

fn validar_flags(args: &[String]) {
    let mut i = 0;
    while i + FLAGS_OBLIGATORIOS.len() <= args.len() {
        let coincide = FLAGS_OBLIGATORIOS
            .iter()
            .enumerate()
            .all(|(j, esperado)| args[i + j] == *esperado);
        if coincide {
            return;
        }
        i += 1;
    }
    eprintln!("faltan flags obligatorios en argv: {args:?}");
    std::process::exit(2);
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

fn leer_initialize(lector: &mut impl BufRead) -> String {
    let v = leer_linea_json(lector);
    let ok = v.get("type").and_then(Value::as_str) == Some("control_request")
        && v.pointer("/request/subtype").and_then(Value::as_str) == Some("initialize");
    let rid = v
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !ok || rid.trim().is_empty() {
        eprintln!("se esperaba control_request/initialize válido, llegó: {v}");
        std::process::exit(3);
    }
    rid
}

fn leer_usuario(lector: &mut impl BufRead) -> String {
    let v = leer_linea_json(lector);
    let ok = v.get("type").and_then(Value::as_str) == Some("user")
        && v.pointer("/message/role").and_then(Value::as_str) == Some("user");
    let contenido = v
        .pointer("/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !ok || contenido.trim().is_empty() {
        eprintln!("se esperaba mensaje user válido, llegó: {v}");
        std::process::exit(3);
    }
    contenido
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
    let lineas: Vec<&str> = texto.lines().filter(|l| !l.trim().is_empty()).collect();
    let es_log = lineas
        .iter()
        .any(|l| l.starts_with("<< ") || l.starts_with(">> "));

    let mut codigo_salida = 0;
    let mut mapa_ids: HashMap<String, String> = HashMap::new();

    if !es_log {
        let _ = leer_initialize(lector);
        let _ = leer_usuario(lector);
        for l in lineas {
            let v: Value = serde_json::from_str(l).expect("fixture JSON válido");
            escribir_json(salida, &v);
        }
    } else {
        let primera_entrada = lineas.iter().find(|l| l.starts_with("<< ")).copied();
        let espera_init_explicito = primera_entrada
            .and_then(|l| serde_json::from_str::<Value>(&l[3..]).ok())
            .is_some_and(|v| {
                v.get("type").and_then(Value::as_str) == Some("control_request")
                    && v.pointer("/request/subtype").and_then(Value::as_str) == Some("initialize")
            });
        if !espera_init_explicito {
            let _ = leer_initialize(lector);
        }

        for l in lineas {
            if let Some(resto) = l.strip_prefix("## exit ") {
                if let Ok(c) = resto.trim().parse::<i32>() {
                    codigo_salida = c;
                }
                continue;
            }
            if l.starts_with("## ") {
                continue;
            }
            if let Some(cuerpo) = l.strip_prefix("<< ") {
                let esperado: Value = serde_json::from_str(cuerpo).expect("fixture << válido");
                validar_entrada(lector, &esperado, &mut mapa_ids);
            } else if let Some(cuerpo) = l.strip_prefix(">> ") {
                let mut evento: Value = serde_json::from_str(cuerpo).expect("fixture >> válido");
                sustituir_request_id(&mut evento, &mapa_ids);
                escribir_json(salida, &evento);
            }
        }
    }

    if std::env::var("AETHER_PRUEBA_SEGUIMIENTO").as_deref() == Ok("1") {
        let texto_seg = leer_usuario(lector);
        let respuesta = format!("seguimiento: {texto_seg}");
        escribir_json(
            salida,
            &json!({
                "type": "assistant",
                "message": {
                    "id": "msg_000000000000000000000099",
                    "model": "claude-haiku-5-5",
                    "role": "assistant",
                    "content": [{"type": "text", "text": respuesta}]
                },
                "session_id": "00000000-0000-4000-8000-000000000003"
            }),
        );
        escribir_json(
            salida,
            &json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": respuesta,
                "session_id": "00000000-0000-4000-8000-000000000003"
            }),
        );
    }

    exigir_eof(lector);
    if codigo_salida != 0 {
        std::process::exit(codigo_salida);
    }
}

fn validar_entrada(
    lector: &mut impl BufRead,
    esperado: &Value,
    mapa_ids: &mut HashMap<String, String>,
) {
    match esperado.get("type").and_then(Value::as_str) {
        Some("control_request") => {
            let sub = esperado.pointer("/request/subtype").and_then(Value::as_str);
            let recibido = leer_linea_json(lector);
            let ok = recibido.get("type").and_then(Value::as_str) == Some("control_request")
                && recibido.pointer("/request/subtype").and_then(Value::as_str) == sub;
            let rid_real = recibido
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !ok || rid_real.trim().is_empty() {
                eprintln!(
                    "control_request inesperado: se esperaba subtype={sub:?}, llegó {recibido}"
                );
                std::process::exit(3);
            }
            if let Some(rid_fijo) = esperado.get("request_id").and_then(Value::as_str) {
                mapa_ids.insert(rid_fijo.to_string(), rid_real.to_string());
            }
        }
        Some("user") => {
            let _ = leer_usuario(lector);
        }
        Some("control_response") => {
            let recibido = leer_linea_json(lector);
            let esp_rid = esperado.pointer("/response/request_id");
            let esp_sub = esperado.pointer("/response/subtype");
            let esp_beh = esperado.pointer("/response/response/behavior");
            let ok = recibido.get("type").and_then(Value::as_str) == Some("control_response")
                && recibido.pointer("/response/request_id") == esp_rid
                && recibido.pointer("/response/subtype") == esp_sub
                && recibido.pointer("/response/response/behavior") == esp_beh;
            if !ok {
                eprintln!("control_response inesperado: esperado {esperado}, llegó {recibido}");
                std::process::exit(3);
            }
            if esp_beh.and_then(Value::as_str) == Some("allow") {
                if recibido.pointer("/response/response/updatedInput")
                    != esperado.pointer("/response/response/updatedInput")
                {
                    eprintln!(
                        "updatedInput inesperado: esperado {}, llegó {}",
                        esperado
                            .pointer("/response/response/updatedInput")
                            .unwrap_or(&Value::Null),
                        recibido
                            .pointer("/response/response/updatedInput")
                            .unwrap_or(&Value::Null),
                    );
                    std::process::exit(3);
                }
            } else if esp_beh.and_then(Value::as_str) == Some("deny") {
                let msg = recibido
                    .pointer("/response/response/message")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if msg.trim().is_empty() {
                    eprintln!("mensaje de denegación vacío en control_response: {recibido}");
                    std::process::exit(3);
                }
            }
        }
        otro => {
            eprintln!("tipo de entrada inesperado en fixture: {otro:?}");
            std::process::exit(2);
        }
    }
}

fn sustituir_request_id(evento: &mut Value, mapa_ids: &HashMap<String, String>) {
    if evento.get("type").and_then(Value::as_str) != Some("control_response") {
        return;
    }
    if let Some(rid) = evento
        .pointer_mut("/response/request_id")
        .and_then(|v| v.as_str().map(str::to_string))
        && let Some(real) = mapa_ids.get(&rid)
        && let Some(slot) = evento.pointer_mut("/response/request_id")
    {
        *slot = Value::String(real.clone());
    }
}

fn emitir_can_use_tool(salida: &mut impl Write, request_id: &str) {
    escribir_json(
        salida,
        &json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Write",
                "input": {"file_path": "C:\\repo\\x.txt", "content": "x"}
            }
        }),
    );
}

/// `<request_id>:<behavior>` de un `control_response`.
fn resumen_respuesta(v: &Value) -> String {
    let rid = v
        .pointer("/response/request_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let comportamiento = v
        .pointer("/response/response/behavior")
        .and_then(Value::as_str)
        .unwrap_or("ninguno");
    format!("{rid}:{comportamiento}")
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

/// Como `esperar_eof`, pero cualquier mensaje de más en stdin es un error.
fn exigir_eof(lector: &mut impl BufRead) {
    let mut linea = String::new();
    loop {
        linea.clear();
        match lector.read_line(&mut linea) {
            Ok(0) | Err(_) => break,
            Ok(_) if linea.trim().is_empty() => {}
            Ok(_) => {
                eprintln!("mensaje inesperado en stdin tras el último esperado: {linea}");
                std::process::exit(3);
            }
        }
    }
}
