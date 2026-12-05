//! Tipos y codificación/decodificación NDJSON del protocolo `stream-json` de Claude Code.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ErrorClaude;

/// Evento emitido por el CLI de Claude Code por stdout.
#[derive(Clone, Debug, PartialEq)]
pub enum EventoClaude {
    SistemaInit(SistemaInit),
    SistemaEstado(SistemaEstado),
    HookIniciado(HookIniciado),
    HookRespondido(HookRespondido),
    TokensPensamiento(TokensPensamiento),
    PermisoDenegado(PermisoDenegado),
    Asistente(MensajeAsistente),
    Usuario(MensajeUsuario),
    EventoStream(EventoStream),
    LimiteTasa(LimiteTasa),
    SolicitudAprobacion(SolicitudAprobacion),
    /// Solicitud `can_use_tool` que la sesión denegó automáticamente sin
    /// retenerla (fuera de turno, entrada enorme...). No admite respuesta.
    SolicitudAprobacionRechazada {
        solicitud: SolicitudAprobacion,
        motivo: String,
    },
    RespuestaControl(RespuestaControl),
    Resultado(ResultadoTurno),
    /// Mensaje JSON cuyo tipo o subtipo no está modelado; conserva el valor crudo.
    Desconocido(Value),
    /// Línea recibida por stdout que no era JSON válido.
    LineaCruda(String),
}

/// Metadatos iniciales emitidos en `system` (`subtype: "init"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SistemaInit {
    pub session_id: String,
    pub cwd: Option<String>,
    pub modelo: Option<String>,
    pub permission_mode: Option<String>,
    pub claude_code_version: Option<String>,
    pub tools: Vec<String>,
}

/// Cambio de estado emitido en `system` (`subtype: "status"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SistemaEstado {
    pub estado: Option<String>,
    pub session_id: Option<String>,
}

/// Inicio de hook (`system` / `hook_started`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookIniciado {
    pub hook_id: Option<String>,
    pub hook_name: Option<String>,
    pub hook_event: Option<String>,
    pub session_id: Option<String>,
}

/// Respuesta de hook (`system` / `hook_response`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookRespondido {
    pub hook_id: Option<String>,
    pub hook_name: Option<String>,
    pub hook_event: Option<String>,
    pub outcome: Option<String>,
    pub exit_code: Option<i32>,
    pub output: Option<String>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub session_id: Option<String>,
}

/// Estimación incremental de tokens de pensamiento (`system` / `thinking_tokens`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokensPensamiento {
    pub estimated_tokens: u64,
    pub estimated_tokens_delta: u64,
    pub session_id: Option<String>,
}

/// Notificación de permiso denegado (`system` / `permission_denied`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermisoDenegado {
    pub tool_name: String,
    pub tool_use_id: Option<String>,
    pub message: String,
    pub session_id: Option<String>,
}

/// Mensaje del asistente con bloques de contenido.
#[derive(Clone, Debug, PartialEq)]
pub struct MensajeAsistente {
    pub id: Option<String>,
    pub modelo: Option<String>,
    pub bloques: Vec<BloqueAsistente>,
    pub stop_reason: Option<String>,
    pub uso: Option<UsoTokens>,
    pub session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub abortado: bool,
}

/// Bloque dentro de `assistant.message.content`.
#[derive(Clone, Debug, PartialEq)]
pub enum BloqueAsistente {
    Texto {
        texto: String,
    },
    Pensamiento {
        pensamiento: String,
        firma: Option<String>,
    },
    UsoHerramienta {
        id: String,
        nombre: String,
        entrada: Value,
    },
    Desconocido(Value),
}

/// Mensaje de rol usuario emitido por el CLI (resultados de herramienta o interrupción).
#[derive(Clone, Debug, PartialEq)]
pub struct MensajeUsuario {
    pub bloques: Vec<BloqueUsuario>,
    pub session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
}

/// Bloque dentro de `user.message.content`.
#[derive(Clone, Debug, PartialEq)]
pub enum BloqueUsuario {
    ResultadoHerramienta {
        tool_use_id: String,
        contenido: ContenidoHerramienta,
        es_error: bool,
    },
    Texto {
        texto: String,
    },
    Desconocido(Value),
}

/// Contenido devuelto por un bloque `tool_result`.
#[derive(Clone, Debug, PartialEq)]
pub enum ContenidoHerramienta {
    Texto(String),
    Otro(Value),
}

impl ContenidoHerramienta {
    /// Devuelve el contenido como texto plano si corresponde a una cadena.
    pub fn como_texto(&self) -> Option<&str> {
        match self {
            Self::Texto(t) => Some(t),
            Self::Otro(_) => None,
        }
    }
}

/// Evento parcial de streaming (`stream_event`).
#[derive(Clone, Debug, PartialEq)]
pub struct EventoStream {
    pub session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub api_message_id: Option<String>,
    pub evento: DeltaStream,
}

/// Carga interna de `stream_event.event`.
#[derive(Clone, Debug, PartialEq)]
pub enum DeltaStream {
    MessageStart {
        id: Option<String>,
        modelo: Option<String>,
    },
    ContentBlockStart {
        index: usize,
        tipo_bloque: String,
        bloque: Value,
    },
    ContentBlockDelta {
        index: usize,
        delta: DeltaBloque,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        stop_reason: Option<String>,
        uso: Option<UsoTokens>,
    },
    MessageStop,
    Desconocido(Value),
}

/// Delta incremental dentro de `content_block_delta`.
#[derive(Clone, Debug, PartialEq)]
pub enum DeltaBloque {
    Texto { texto: String },
    Desconocido(Value),
}

/// Información de límites de tasa (`rate_limit_event`).
#[derive(Clone, Debug, PartialEq)]
pub struct LimiteTasa {
    pub estado: Option<String>,
    pub tipo_limite: Option<String>,
    pub utilizacion: Option<f64>,
    pub reinicia_en: Option<i64>,
    pub session_id: Option<String>,
    pub info: Value,
}

/// Solicitud de aprobación interactiva (`control_request` / `can_use_tool`).
///
/// Seguridad: `display_name`, `tool_use_id`, `descripcion` y `entrada` vienen
/// del subproceso y son datos no confiables. La capa que los muestre al
/// usuario debe escapar su contenido (control, secuencias de terminal, texto
/// bidi, marcado) antes de renderizarlos.
#[derive(Clone, Debug, PartialEq)]
pub struct SolicitudAprobacion {
    pub request_id: String,
    pub tool_name: String,
    pub display_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub descripcion: Option<String>,
    pub entrada: Value,
    pub sugerencias: Vec<Value>,
}

/// Decisión del host frente a una solicitud `can_use_tool`.
#[derive(Clone, Debug, PartialEq)]
pub enum DecisionAprobacion {
    /// Permite ejecutar la herramienta; si `entrada_actualizada` es `None`,
    /// se reenvía la entrada original de la solicitud.
    Permitir { entrada_actualizada: Option<Value> },
    /// Deniega la ejecución con un motivo visible para el modelo.
    Denegar { mensaje: String },
}

/// Respuesta de control emitida por el CLI (`control_response`).
///
/// Seguridad: `subtype` y `error` (igual que `payload`) vienen del subproceso
/// y son datos no confiables. La capa que los muestre debe escapar su contenido.
#[derive(Clone, Debug, PartialEq)]
pub struct RespuestaControl {
    pub request_id: String,
    pub subtype: String,
    pub payload: Option<Value>,
    pub error: Option<String>,
}

/// Resultado final de un turno (`result`).
#[derive(Clone, Debug, PartialEq)]
pub struct ResultadoTurno {
    pub subtype: String,
    pub es_error: bool,
    pub resultado: Option<String>,
    pub errores: Vec<String>,
    pub session_id: Option<String>,
    pub stop_reason: Option<String>,
    pub terminal_reason: Option<String>,
    pub num_turns: Option<u64>,
    pub duracion_ms: Option<u64>,
    pub duracion_api_ms: Option<u64>,
    pub costo_total_usd: Option<f64>,
    pub uso: Option<UsoTokens>,
    pub permisos_denegados: Vec<DenegacionPermiso>,
}

/// Herramienta denegada reportada en `result.permission_denials`.
#[derive(Clone, Debug, PartialEq)]
pub struct DenegacionPermiso {
    pub tool_name: String,
    pub tool_use_id: Option<String>,
    pub tool_input: Value,
}

/// Contadores de uso de tokens reportados por el CLI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsoTokens {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub output_tokens_details: Option<DetalleTokensSalida>,
}

/// Desglose adicional de tokens de salida.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetalleTokensSalida {
    #[serde(default)]
    pub thinking_tokens: u64,
}

/// Decodifica una línea JSON serializada en un `EventoClaude`.
pub fn decodificar_str(linea: &str) -> Result<EventoClaude, ErrorClaude> {
    let valor: Value = serde_json::from_str(linea)?;
    decodificar_valor(valor)
}

/// Decodifica un `serde_json::Value` en un `EventoClaude`.
///
/// Tipos o subtipos no modelados se devuelven como `EventoClaude::Desconocido`
/// conservando el JSON original. Los mensajes críticos malformados (solicitudes
/// de aprobación o respuestas de control sin identificadores) fallan con
/// `ErrorClaude::Protocolo`.
pub fn decodificar_valor(valor: Value) -> Result<EventoClaude, ErrorClaude> {
    let Some(tipo) = valor.get("type").and_then(Value::as_str) else {
        return Ok(EventoClaude::Desconocido(valor));
    };
    let evento = match tipo {
        "system" => decodificar_sistema(&valor)?,
        "assistant" => Some(EventoClaude::Asistente(decodificar_asistente(&valor))),
        "user" => Some(EventoClaude::Usuario(decodificar_usuario(&valor))),
        "stream_event" => decodificar_stream(&valor).map(EventoClaude::EventoStream),
        "rate_limit_event" => Some(EventoClaude::LimiteTasa(decodificar_limite(&valor))),
        "control_request" => decodificar_solicitud_control(&valor)?,
        "control_response" => Some(EventoClaude::RespuestaControl(
            decodificar_respuesta_control(&valor)?,
        )),
        "result" => Some(EventoClaude::Resultado(decodificar_resultado(&valor))),
        _ => None,
    };
    Ok(evento.unwrap_or(EventoClaude::Desconocido(valor)))
}

fn texto(v: &Value, clave: &str) -> Option<String> {
    v.get(clave).and_then(Value::as_str).map(str::to_owned)
}

/// Longitud máxima en bytes de los identificadores que vienen del subproceso.
const MAX_LONGITUD_IDENTIFICADOR: usize = 256;

/// Caracteres de formato invisibles o de dirección bidi que no deben aparecer
/// en identificadores: U+00AD, U+061C, U+200B..U+200F, U+2028..U+202E,
/// U+2060..U+206F, U+FEFF, U+180E, U+FFF9..U+FFFB, los caracteres de
/// etiqueta U+E0000..U+E007F y los selectores de variación U+FE00..U+FE0F y
/// U+E0100..U+E01EF.
fn es_formato_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{180E}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// Sanea texto multilínea del subproceso (p. ej. su stderr): sin secuencias de terminal ni
/// caracteres de control o de formato invisibles, salvo `\n` y `\t`.
pub(crate) fn texto_visible_multilinea(valor: &str) -> String {
    crate::saneo::texto_visible_multilinea(valor, |c| c.is_control() || es_formato_invisible(c))
}

/// Motivo por el que un identificador no es aceptable, si no lo es: demasiado
/// largo o con caracteres de control o de formato bidi/invisibles, que podrían
/// inyectar secuencias en logs o terminal al interpolarse en mensajes de error.
fn problema_identificador(valor: &str) -> Option<String> {
    if valor.len() > MAX_LONGITUD_IDENTIFICADOR {
        return Some(format!(
            "demasiado largo (máximo {MAX_LONGITUD_IDENTIFICADOR} bytes)"
        ));
    }
    if valor
        .chars()
        .any(|c| c.is_control() || es_formato_invisible(c))
    {
        return Some("contiene caracteres de control o de formato invisibles".to_string());
    }
    None
}

/// Rechaza (fail-closed) identificadores que vienen del subproceso.
fn identificador_seguro(campo: &str, valor: String) -> Result<String, ErrorClaude> {
    match problema_identificador(&valor) {
        Some(motivo) => Err(ErrorClaude::Protocolo(format!("{campo} {motivo}"))),
        None => Ok(valor),
    }
}

fn texto_no_vacio(v: &Value, clave: &str) -> Option<String> {
    texto(v, clave).filter(|s| !s.trim().is_empty())
}

fn entero(v: &Value, clave: &str) -> Option<u64> {
    v.get(clave).and_then(Value::as_u64)
}

fn indice(v: &Value) -> Option<usize> {
    entero(v, "index").and_then(|i| usize::try_from(i).ok())
}

fn uso(v: Option<&Value>) -> Option<UsoTokens> {
    v.filter(|u| u.is_object())
        .and_then(|u| UsoTokens::deserialize(u).ok())
}

fn decodificar_sistema(v: &Value) -> Result<Option<EventoClaude>, ErrorClaude> {
    let session_id = texto(v, "session_id");
    let evento = match v.get("subtype").and_then(Value::as_str) {
        Some("init") => {
            let session_id = texto_no_vacio(v, "session_id")
                .ok_or_else(|| ErrorClaude::Protocolo("system/init sin session_id".to_string()))?;
            let tools = v
                .get("tools")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            EventoClaude::SistemaInit(SistemaInit {
                session_id,
                cwd: texto(v, "cwd"),
                modelo: texto(v, "model"),
                permission_mode: texto(v, "permissionMode"),
                claude_code_version: texto(v, "claude_code_version"),
                tools,
            })
        }
        Some("status") => EventoClaude::SistemaEstado(SistemaEstado {
            estado: texto(v, "status"),
            session_id,
        }),
        Some("hook_started") => EventoClaude::HookIniciado(HookIniciado {
            hook_id: texto(v, "hook_id"),
            hook_name: texto(v, "hook_name"),
            hook_event: texto(v, "hook_event"),
            session_id,
        }),
        Some("hook_response") => EventoClaude::HookRespondido(HookRespondido {
            hook_id: texto(v, "hook_id"),
            hook_name: texto(v, "hook_name"),
            hook_event: texto(v, "hook_event"),
            outcome: texto(v, "outcome"),
            exit_code: v
                .get("exit_code")
                .and_then(Value::as_i64)
                .and_then(|c| i32::try_from(c).ok()),
            output: texto(v, "output"),
            stdout: texto(v, "stdout"),
            stderr: texto(v, "stderr"),
            session_id,
        }),
        Some("thinking_tokens") => EventoClaude::TokensPensamiento(TokensPensamiento {
            estimated_tokens: entero(v, "estimated_tokens").unwrap_or(0),
            estimated_tokens_delta: entero(v, "estimated_tokens_delta").unwrap_or(0),
            session_id,
        }),
        Some("permission_denied") => EventoClaude::PermisoDenegado(PermisoDenegado {
            tool_name: texto(v, "tool_name").unwrap_or_default(),
            tool_use_id: texto(v, "tool_use_id"),
            message: texto(v, "message").unwrap_or_default(),
            session_id,
        }),
        _ => return Ok(None),
    };
    Ok(Some(evento))
}

fn decodificar_asistente(v: &Value) -> MensajeAsistente {
    let mensaje = v.get("message").unwrap_or(&Value::Null);
    let bloques = match mensaje.get("content") {
        Some(Value::Array(a)) => a.iter().map(bloque_asistente).collect(),
        Some(Value::String(s)) => vec![BloqueAsistente::Texto { texto: s.clone() }],
        _ => Vec::new(),
    };
    MensajeAsistente {
        id: texto(mensaje, "id"),
        modelo: texto(mensaje, "model"),
        bloques,
        stop_reason: texto(mensaje, "stop_reason"),
        uso: uso(mensaje.get("usage")),
        session_id: texto(v, "session_id"),
        parent_tool_use_id: texto(v, "parent_tool_use_id"),
        abortado: v.get("aborted").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn bloque_asistente(b: &Value) -> BloqueAsistente {
    let desconocido = || BloqueAsistente::Desconocido(b.clone());
    match b.get("type").and_then(Value::as_str) {
        Some("text") => match texto(b, "text") {
            Some(texto) => BloqueAsistente::Texto { texto },
            None => desconocido(),
        },
        Some("thinking") => match texto(b, "thinking") {
            Some(pensamiento) => BloqueAsistente::Pensamiento {
                pensamiento,
                firma: texto(b, "signature"),
            },
            None => desconocido(),
        },
        Some("tool_use") => match (texto(b, "id"), texto(b, "name")) {
            (Some(id), Some(nombre)) => BloqueAsistente::UsoHerramienta {
                id,
                nombre,
                entrada: b.get("input").cloned().unwrap_or(Value::Null),
            },
            _ => desconocido(),
        },
        _ => desconocido(),
    }
}

fn decodificar_usuario(v: &Value) -> MensajeUsuario {
    let mensaje = v.get("message").unwrap_or(&Value::Null);
    let bloques = match mensaje.get("content") {
        Some(Value::Array(a)) => a.iter().map(bloque_usuario).collect(),
        Some(Value::String(s)) => vec![BloqueUsuario::Texto { texto: s.clone() }],
        _ => Vec::new(),
    };
    MensajeUsuario {
        bloques,
        session_id: texto(v, "session_id"),
        parent_tool_use_id: texto(v, "parent_tool_use_id"),
    }
}

fn bloque_usuario(b: &Value) -> BloqueUsuario {
    let desconocido = || BloqueUsuario::Desconocido(b.clone());
    match b.get("type").and_then(Value::as_str) {
        Some("text") => match texto(b, "text") {
            Some(texto) => BloqueUsuario::Texto { texto },
            None => desconocido(),
        },
        Some("tool_result") => match texto(b, "tool_use_id") {
            Some(tool_use_id) => {
                let contenido = match b.get("content") {
                    Some(Value::String(s)) => ContenidoHerramienta::Texto(s.clone()),
                    Some(otro) => ContenidoHerramienta::Otro(otro.clone()),
                    None => ContenidoHerramienta::Otro(Value::Null),
                };
                BloqueUsuario::ResultadoHerramienta {
                    tool_use_id,
                    contenido,
                    es_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                }
            }
            None => desconocido(),
        },
        _ => desconocido(),
    }
}

fn decodificar_stream(v: &Value) -> Option<EventoStream> {
    let ev = v.get("event").filter(|e| e.is_object())?;
    let desconocido = || DeltaStream::Desconocido(ev.clone());
    let evento = match ev.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            let m = ev.get("message").unwrap_or(&Value::Null);
            DeltaStream::MessageStart {
                id: texto(m, "id"),
                modelo: texto(m, "model"),
            }
        }
        Some("content_block_start") => {
            let bloque = ev.get("content_block").cloned().unwrap_or(Value::Null);
            match (indice(ev), texto(&bloque, "type")) {
                (Some(index), Some(tipo_bloque)) => DeltaStream::ContentBlockStart {
                    index,
                    tipo_bloque,
                    bloque,
                },
                _ => desconocido(),
            }
        }
        Some("content_block_delta") => {
            let delta = ev.get("delta").unwrap_or(&Value::Null);
            let delta = match (
                delta.get("type").and_then(Value::as_str),
                texto(delta, "text"),
            ) {
                (Some("text_delta"), Some(texto)) => DeltaBloque::Texto { texto },
                _ => DeltaBloque::Desconocido(delta.clone()),
            };
            match indice(ev) {
                Some(index) => DeltaStream::ContentBlockDelta { index, delta },
                None => desconocido(),
            }
        }
        Some("content_block_stop") => match indice(ev) {
            Some(index) => DeltaStream::ContentBlockStop { index },
            None => desconocido(),
        },
        Some("message_delta") => DeltaStream::MessageDelta {
            stop_reason: ev.get("delta").and_then(|d| texto(d, "stop_reason")),
            uso: uso(ev.get("usage")),
        },
        Some("message_stop") => DeltaStream::MessageStop,
        _ => desconocido(),
    };
    Some(EventoStream {
        session_id: texto(v, "session_id"),
        parent_tool_use_id: texto(v, "parent_tool_use_id"),
        api_message_id: texto(v, "api_message_id"),
        evento,
    })
}

fn decodificar_limite(v: &Value) -> LimiteTasa {
    let info = v.get("rate_limit_info").cloned().unwrap_or(Value::Null);
    LimiteTasa {
        estado: texto(&info, "status"),
        tipo_limite: texto(&info, "rateLimitType"),
        utilizacion: info.get("utilization").and_then(Value::as_f64),
        reinicia_en: info.get("resetsAt").and_then(Value::as_i64),
        session_id: texto(v, "session_id"),
        info,
    }
}

fn decodificar_solicitud_control(v: &Value) -> Result<Option<EventoClaude>, ErrorClaude> {
    let Some(req) = v.get("request").filter(|r| r.is_object()) else {
        return Ok(None);
    };
    if req.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
        return Ok(None);
    }
    let request_id = texto_no_vacio(v, "request_id")
        .ok_or_else(|| ErrorClaude::Protocolo("can_use_tool sin request_id válido".to_string()))?;
    let request_id = identificador_seguro("request_id", request_id)?;
    let tool_name = texto_no_vacio(req, "tool_name")
        .ok_or_else(|| ErrorClaude::Protocolo("can_use_tool sin tool_name válido".to_string()))?;
    let tool_name = identificador_seguro("tool_name", tool_name)?;
    let entrada = req
        .get("input")
        .filter(|e| e.is_object())
        .cloned()
        .ok_or_else(|| ErrorClaude::Protocolo("can_use_tool sin input válido".to_string()))?;
    let sugerencias = req
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(Some(EventoClaude::SolicitudAprobacion(
        SolicitudAprobacion {
            request_id,
            tool_name,
            display_name: texto(req, "display_name"),
            tool_use_id: texto(req, "tool_use_id"),
            descripcion: texto(req, "description"),
            entrada,
            sugerencias,
        },
    )))
}

fn decodificar_respuesta_control(v: &Value) -> Result<RespuestaControl, ErrorClaude> {
    let resp = v
        .get("response")
        .filter(|r| r.is_object())
        .ok_or_else(|| ErrorClaude::Protocolo("control_response sin response".to_string()))?;
    let request_id = texto_no_vacio(resp, "request_id").ok_or_else(|| {
        ErrorClaude::Protocolo("control_response sin request_id válido".to_string())
    })?;
    let request_id = identificador_seguro("request_id", request_id)?;
    let subtype = texto_no_vacio(resp, "subtype")
        .ok_or_else(|| ErrorClaude::Protocolo("control_response sin subtype válido".to_string()))?;
    Ok(RespuestaControl {
        request_id,
        subtype,
        payload: resp.get("response").cloned(),
        error: texto(resp, "error"),
    })
}

fn decodificar_resultado(v: &Value) -> ResultadoTurno {
    let errores = v
        .get("errors")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|e| match e {
                    Value::String(s) => s.clone(),
                    otro => otro.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let permisos_denegados = v
        .get("permission_denials")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|d| DenegacionPermiso {
                    tool_name: texto(d, "tool_name").unwrap_or_default(),
                    tool_use_id: texto(d, "tool_use_id"),
                    tool_input: d.get("tool_input").cloned().unwrap_or(Value::Null),
                })
                .collect()
        })
        .unwrap_or_default();
    ResultadoTurno {
        subtype: texto(v, "subtype").unwrap_or_default(),
        es_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(false),
        resultado: texto(v, "result"),
        errores,
        session_id: texto(v, "session_id"),
        stop_reason: texto(v, "stop_reason"),
        terminal_reason: texto(v, "terminal_reason"),
        num_turns: entero(v, "num_turns"),
        duracion_ms: entero(v, "duration_ms"),
        duracion_api_ms: entero(v, "duration_api_ms"),
        costo_total_usd: v.get("total_cost_usd").and_then(Value::as_f64),
        uso: uso(v.get("usage")),
        permisos_denegados,
    }
}

fn validar_request_id(request_id: &str) -> Result<(), ErrorClaude> {
    if request_id.trim().is_empty() {
        return Err(ErrorClaude::EntradaInvalida("request_id vacío".to_string()));
    }
    match problema_identificador(request_id) {
        Some(motivo) => Err(ErrorClaude::EntradaInvalida(format!("request_id {motivo}"))),
        None => Ok(()),
    }
}

fn solicitud_control(request_id: &str, subtype: &str) -> Result<Value, ErrorClaude> {
    validar_request_id(request_id)?;
    Ok(json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {"subtype": subtype}
    }))
}

/// Codifica la solicitud de control `initialize`.
pub fn codificar_inicializacion(request_id: &str) -> Result<Value, ErrorClaude> {
    solicitud_control(request_id, "initialize")
}

/// Codifica un mensaje de usuario para enviarlo por stdin.
pub fn codificar_mensaje_usuario(contenido: &str) -> Result<Value, ErrorClaude> {
    if contenido.trim().is_empty() {
        return Err(ErrorClaude::EntradaInvalida(
            "mensaje de usuario vacío".to_string(),
        ));
    }
    Ok(json!({
        "type": "user",
        "message": {"role": "user", "content": contenido}
    }))
}

/// Codifica la respuesta `control_response` para una solicitud `can_use_tool`.
pub fn codificar_respuesta_aprobacion(
    request_id: &str,
    decision: &DecisionAprobacion,
    entrada_original: Option<&Value>,
) -> Result<Value, ErrorClaude> {
    validar_request_id(request_id)?;
    let respuesta = match decision {
        DecisionAprobacion::Permitir {
            entrada_actualizada,
        } => {
            let entrada = entrada_actualizada
                .as_ref()
                .or(entrada_original)
                .ok_or_else(|| {
                    ErrorClaude::EntradaInvalida(
                        "permitir requiere la entrada original o una actualizada".to_string(),
                    )
                })?;
            json!({"behavior": "allow", "updatedInput": entrada})
        }
        DecisionAprobacion::Denegar { mensaje } => {
            if mensaje.trim().is_empty() {
                return Err(ErrorClaude::EntradaInvalida(
                    "mensaje de denegación vacío".to_string(),
                ));
            }
            json!({"behavior": "deny", "message": mensaje})
        }
    };
    Ok(json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": respuesta
        }
    }))
}

/// Codifica la solicitud de control `interrupt` para detener el turno activo.
pub fn codificar_interrupcion(request_id: &str) -> Result<Value, ErrorClaude> {
    solicitud_control(request_id, "interrupt")
}
