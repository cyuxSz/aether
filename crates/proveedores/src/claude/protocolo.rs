//! Tipos y codificación/decodificación NDJSON del protocolo `stream-json` de Claude Code.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
        todo!("pendiente de implementar")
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
    let _ = linea;
    todo!("pendiente de implementar")
}

/// Decodifica un `serde_json::Value` en un `EventoClaude`.
pub fn decodificar_valor(valor: Value) -> Result<EventoClaude, ErrorClaude> {
    let _ = valor;
    todo!("pendiente de implementar")
}

/// Codifica la solicitud de control `initialize`.
pub fn codificar_inicializacion(request_id: &str) -> Result<Value, ErrorClaude> {
    let _ = request_id;
    todo!("pendiente de implementar")
}

/// Codifica un mensaje de usuario para enviarlo por stdin.
pub fn codificar_mensaje_usuario(contenido: &str) -> Result<Value, ErrorClaude> {
    let _ = contenido;
    todo!("pendiente de implementar")
}

/// Codifica la respuesta `control_response` para una solicitud `can_use_tool`.
pub fn codificar_respuesta_aprobacion(
    request_id: &str,
    decision: &DecisionAprobacion,
    entrada_original: Option<&Value>,
) -> Result<Value, ErrorClaude> {
    let _ = (request_id, decision, entrada_original);
    todo!("pendiente de implementar")
}

/// Codifica la solicitud de control `interrupt` para detener el turno activo.
pub fn codificar_interrupcion(request_id: &str) -> Result<Value, ErrorClaude> {
    let _ = request_id;
    todo!("pendiente de implementar")
}
