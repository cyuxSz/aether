//! Orquestador por eventos: `decidir` (puro) y `aplicar` (proyeccion en memoria).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::dominio::{
    Aprobacion, CheckpointTurno, EstadoAprobacion, EstadoCuota, EstadoHilo, EstadoTurno, Hilo,
    Instante, Mensaje, Proyecto, Rol, Turno, UMBRAL_AVISO_CUOTA_PCT, WorktreeHilo,
};
use crate::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};

/// Intencion del usuario o del sistema. Los ids vienen dentro del comando.
#[derive(Clone, Debug, PartialEq)]
pub enum Comando {
    CrearProyecto {
        id: ProyectoId,
        nombre: String,
        ruta: String,
    },
    CrearHilo {
        id: HiloId,
        proyecto: ProyectoId,
        titulo: String,
        proveedor: String,
    },
    EnviarMensajeUsuario {
        id: MensajeId,
        hilo: HiloId,
        contenido: String,
    },
    IniciarTurno {
        id: TurnoId,
        hilo: HiloId,
    },
    AgregarSalidaAsistente {
        id: MensajeId,
        turno: TurnoId,
        contenido: String,
    },
    PedirAprobacion {
        id: AprobacionId,
        turno: TurnoId,
        descripcion: String,
    },
    ResolverAprobacion {
        id: AprobacionId,
        aprobada: bool,
    },
    TerminarTurno {
        turno: TurnoId,
        exito: bool,
    },
    CancelarTurno {
        turno: TurnoId,
    },
    AsignarWorktree {
        hilo: HiloId,
        ruta: String,
        rama: String,
    },
    RegistrarCheckpoint {
        turno: TurnoId,
        numero: u32,
        referencia: String,
        commit: String,
    },
    /// Cierra un turno que quedo sin respuesta del agente; igual que
    /// `CancelarTurno`, pero termina en `EstadoTurno::Interrumpido`.
    InterrumpirTurno {
        turno: TurnoId,
    },
    /// Registra una lectura de cuota de un proveedor de agentes.
    ActualizarCuota {
        proveedor: String,
        usado_pct: Option<u8>,
        ventana: Option<String>,
        reinicio: Option<Instante>,
        agotada: bool,
        costo_usd: Option<f64>,
    },
}

/// Hecho ya decidido; es lo que se guarda en el log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum Evento {
    ProyectoCreado {
        proyecto: Proyecto,
    },
    HiloCreado {
        hilo: Hilo,
    },
    MensajeAgregado {
        mensaje: Mensaje,
    },
    TurnoIniciado {
        turno: Turno,
    },
    AprobacionSolicitada {
        aprobacion: Aprobacion,
    },
    AprobacionResuelta {
        aprobacion: AprobacionId,
        turno: TurnoId,
        estado: EstadoAprobacion,
    },
    TurnoTerminado {
        turno: TurnoId,
        hilo: HiloId,
        estado: EstadoTurno,
        fin: Instante,
    },
    WorktreeAsignado {
        worktree: WorktreeHilo,
    },
    CheckpointRegistrado {
        checkpoint: CheckpointTurno,
    },
    CuotaActualizada {
        cuota: EstadoCuota,
    },
    /// La cuota cruzo el umbral de aviso o se agoto.
    AvisoCuota {
        cuota: EstadoCuota,
        umbral_pct: u8,
    },
}

impl Evento {
    /// Nombre del evento; coincide con el campo `tipo` serializado.
    pub fn tipo(&self) -> &'static str {
        match self {
            Self::ProyectoCreado { .. } => "proyecto_creado",
            Self::HiloCreado { .. } => "hilo_creado",
            Self::MensajeAgregado { .. } => "mensaje_agregado",
            Self::TurnoIniciado { .. } => "turno_iniciado",
            Self::AprobacionSolicitada { .. } => "aprobacion_solicitada",
            Self::AprobacionResuelta { .. } => "aprobacion_resuelta",
            Self::TurnoTerminado { .. } => "turno_terminado",
            Self::WorktreeAsignado { .. } => "worktree_asignado",
            Self::CheckpointRegistrado { .. } => "checkpoint_registrado",
            Self::CuotaActualizada { .. } => "cuota_actualizada",
            Self::AvisoCuota { .. } => "aviso_cuota",
        }
    }
}

/// Motivo por el que un comando se rechaza.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ErrorDecision {
    #[error("el campo `{campo}` no puede estar vacio")]
    NombreVacio { campo: &'static str },
    #[error("la ruta no puede estar vacia")]
    RutaVacia { campo: &'static str },
    #[error("el contenido no puede estar vacio")]
    ContenidoVacio { campo: &'static str },
    #[error("el proyecto {0} ya existe")]
    ProyectoYaExiste(ProyectoId),
    #[error("el proyecto {0} no existe")]
    ProyectoNoExiste(ProyectoId),
    #[error("el hilo {0} ya existe")]
    HiloYaExiste(HiloId),
    #[error("el hilo {0} no existe")]
    HiloNoExiste(HiloId),
    #[error("el turno {0} ya existe")]
    TurnoYaExiste(TurnoId),
    #[error("el turno {0} no existe")]
    TurnoNoExiste(TurnoId),
    #[error("el hilo {0} ya tiene un turno activo")]
    TurnoActivoEnHilo(HiloId),
    #[error("el turno {0} no esta corriendo")]
    TurnoNoCorriendo(TurnoId),
    #[error("el turno {0} ya termino")]
    TurnoYaTerminado(TurnoId),
    #[error("la aprobacion {0} ya existe")]
    AprobacionYaExiste(AprobacionId),
    #[error("la aprobacion {0} no existe")]
    AprobacionNoExiste(AprobacionId),
    #[error("la aprobacion {0} ya fue resuelta")]
    AprobacionYaResuelta(AprobacionId),
    #[error("el hilo {0} ya tiene un worktree asignado")]
    WorktreeYaAsignado(HiloId),
    #[error("el turno {0} ya tiene un checkpoint registrado")]
    CheckpointYaRegistrado(TurnoId),
    #[error("el campo `{campo}` del checkpoint no es valido")]
    CheckpointInvalido { campo: &'static str },
    #[error("el campo `{campo}` del worktree no es valido")]
    WorktreeInvalido { campo: &'static str },
    #[error("la ruta de worktree `{0}` ya esta asignada a otro hilo")]
    WorktreeRutaEnUso(String),
    #[error("la rama `{0}` ya esta asignada a otro hilo")]
    WorktreeRamaEnUso(String),
    #[error("el porcentaje {0} supera 100")]
    PorcentajeInvalido(u8),
    #[error("el costo debe ser finito y no negativo")]
    CostoInvalido,
}

/// Contadores de entidades retenidas en memoria dentro de `Estado`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TamanoEstado {
    pub proyectos: usize,
    pub hilos: usize,
    pub turnos: usize,
    pub aprobaciones: usize,
}

/// Estado persistido de las entidades cerradas que refiere un comando y que
/// ya no estan en memoria. Permite a `decidir_con_historico` rechazar con el
/// mismo error que si siguieran en `Estado`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoricoDecision {
    pub turno: Option<EstadoTurno>,
    pub aprobacion: Option<EstadoAprobacion>,
}

/// Proyeccion en memoria (sin mensajes). Mapas ordenados para ser determinista.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Estado {
    proyectos: BTreeMap<ProyectoId, Proyecto>,
    hilos: BTreeMap<HiloId, Hilo>,
    turnos: BTreeMap<TurnoId, Turno>,
    aprobaciones: BTreeMap<AprobacionId, Aprobacion>,
    /// Hilos que ya tienen worktree asignado (solo ids).
    hilos_con_worktree: BTreeSet<HiloId>,
    /// Rutas de worktree ya asignadas (normalizadas).
    rutas_asignadas: BTreeSet<String>,
    /// Ramas ya asignadas.
    ramas_asignadas: BTreeSet<String>,
    /// Turnos activos que ya tienen checkpoint registrado (solo ids).
    turnos_con_checkpoint: BTreeSet<TurnoId>,
    cuotas: BTreeMap<String, EstadoCuota>,
}

impl Estado {
    /// Todos los proyectos, en orden de id.
    pub fn proyectos(&self) -> impl Iterator<Item = &Proyecto> {
        self.proyectos.values()
    }

    /// Todos los hilos, en orden de id.
    pub fn hilos(&self) -> impl Iterator<Item = &Hilo> {
        self.hilos.values()
    }

    /// Cantidad de entidades retenidas actualmente en memoria.
    pub fn tamano(&self) -> TamanoEstado {
        TamanoEstado {
            proyectos: self.proyectos.len(),
            hilos: self.hilos.len(),
            turnos: self.turnos.len(),
            aprobaciones: self.aprobaciones.len(),
        }
    }

    pub fn proyecto(&self, id: ProyectoId) -> Option<&Proyecto> {
        self.proyectos.get(&id)
    }

    pub fn hilo(&self, id: HiloId) -> Option<&Hilo> {
        self.hilos.get(&id)
    }

    pub fn turno(&self, id: TurnoId) -> Option<&Turno> {
        self.turnos.get(&id)
    }

    pub fn aprobacion(&self, id: AprobacionId) -> Option<&Aprobacion> {
        self.aprobaciones.get(&id)
    }

    /// Turnos no terminales retenidos en memoria, en orden de id.
    pub fn turnos_activos(&self) -> impl Iterator<Item = &Turno> {
        self.turnos.values().filter(|t| !t.estado.es_terminal())
    }

    /// Ultima lectura de cuota del proveedor (el nombre se normaliza).
    pub fn cuota(&self, proveedor: &str) -> Option<&EstadoCuota> {
        self.cuotas.get(&normalizar_proveedor(proveedor))
    }

    /// Ultimas lecturas de cuota por proveedor normalizado.
    pub fn cuotas(&self) -> &BTreeMap<String, EstadoCuota> {
        &self.cuotas
    }

    /// Turno no terminal del hilo, si lo hay.
    pub fn turno_activo(&self, hilo: HiloId) -> Option<&Turno> {
        self.turnos
            .values()
            .find(|t| t.hilo == hilo && !t.estado.es_terminal())
    }

    /// `true` si el hilo ya tiene worktree asignado.
    pub fn tiene_worktree(&self, hilo: HiloId) -> bool {
        self.hilos_con_worktree.contains(&hilo)
    }

    /// Construye el estado desde entidades ya persistidas (uso del almacen al reabrir).
    /// Solo retiene turnos no terminales, aprobaciones pendientes y los
    /// checkpoints de esos turnos.
    pub(crate) fn cargar(
        proyectos: Vec<Proyecto>,
        hilos: Vec<Hilo>,
        turnos: Vec<Turno>,
        aprobaciones: Vec<Aprobacion>,
        worktrees: Vec<WorktreeHilo>,
        turnos_con_checkpoint: Vec<TurnoId>,
        cuotas: Vec<EstadoCuota>,
    ) -> Self {
        let turnos: BTreeMap<TurnoId, Turno> = turnos
            .into_iter()
            .filter(|x| !x.estado.es_terminal())
            .map(|x| (x.id, x))
            .collect();
        let turnos_con_checkpoint = turnos_con_checkpoint
            .into_iter()
            .filter(|t| turnos.contains_key(t))
            .collect();
        Self {
            proyectos: proyectos.into_iter().map(|x| (x.id, x)).collect(),
            hilos: hilos.into_iter().map(|x| (x.id, x)).collect(),
            turnos,
            aprobaciones: aprobaciones
                .into_iter()
                .filter(|x| x.estado == EstadoAprobacion::Pendiente)
                .map(|x| (x.id, x))
                .collect(),
            hilos_con_worktree: worktrees.iter().map(|w| w.hilo).collect(),
            rutas_asignadas: worktrees.iter().map(|w| clave_ruta(&w.ruta)).collect(),
            ramas_asignadas: worktrees.iter().map(|w| w.rama.clone()).collect(),
            turnos_con_checkpoint,
            cuotas: cuotas
                .into_iter()
                .map(|x| (x.proveedor.clone(), x))
                .collect(),
        }
    }
}

/// Clave canonica de un proveedor: sin espacios externos y en minusculas.
pub fn normalizar_proveedor(proveedor: &str) -> String {
    proveedor.trim().to_ascii_lowercase()
}

/// `true` si la lectura alcanza el umbral de aviso.
fn sobre_umbral(usado_pct: Option<u8>) -> bool {
    usado_pct.is_some_and(|p| p >= UMBRAL_AVISO_CUOTA_PCT)
}

/// Fusiona una lectura entrante con la previa del mismo proveedor.
fn fusionar_cuota(previa: Option<&EstadoCuota>, entrante: EstadoCuota) -> EstadoCuota {
    let EstadoCuota {
        proveedor,
        usado_pct,
        ventana,
        reinicio,
        agotada,
        costo_usd,
        actualizado,
    } = entrante;
    let ventana = ventana.or_else(|| previa.and_then(|p| p.ventana.clone()));
    let costo_usd = costo_usd.or_else(|| previa.and_then(|p| p.costo_usd));
    let (usado_pct, reinicio, agotada) = if agotada {
        (
            usado_pct.or_else(|| previa.and_then(|p| p.usado_pct)),
            reinicio.or_else(|| previa.and_then(|p| p.reinicio)),
            true,
        )
    } else if usado_pct.is_some() {
        // Una lectura completa reemplaza el reinicio (uno vencido se limpia).
        (usado_pct, reinicio, false)
    } else {
        // Lectura parcial: no borra lo que ya se sabia de la ventana.
        (
            previa.and_then(|p| p.usado_pct),
            reinicio.or_else(|| previa.and_then(|p| p.reinicio)),
            previa.is_some_and(|p| p.agotada),
        )
    };
    EstadoCuota {
        proveedor,
        usado_pct,
        ventana,
        reinicio,
        agotada,
        costo_usd,
        actualizado,
    }
}

fn vacio(texto: &str) -> bool {
    texto.trim().is_empty()
}

/// Prefijo obligatorio de las referencias de checkpoint.
const PREFIJO_CHECKPOINT: &str = "refs/aether/checkpoints/";

/// Referencia exacta esperada para el checkpoint `numero` del hilo.
pub(crate) fn referencia_esperada(hilo: HiloId, numero: u32) -> String {
    format!("{PREFIJO_CHECKPOINT}{hilo}/{numero}")
}

/// Ruta absoluta formada solo por componentes normales (sin `.` ni `..`) y
/// sin caracteres de control.
pub(crate) fn ruta_worktree_valida(ruta: &str) -> bool {
    use std::path::{Component, Path, Prefix};
    if ruta.chars().any(char::is_control)
        || ruta
            .split(['/', '\\'])
            .any(|parte| parte == "." || parte == "..")
    {
        return false;
    }
    let path = Path::new(ruta);
    if !path.is_absolute() || !path.has_root() {
        return false;
    }
    let mut componentes = path.components();
    let inicio = match componentes.next() {
        Some(Component::RootDir) => true,
        // Solo unidades con letra; se rechazan UNC, dispositivos y otros verbatim.
        Some(Component::Prefix(p)) => {
            matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }
        _ => false,
    };
    inicio && componentes.all(|c| matches!(c, Component::Normal(_) | Component::RootDir))
}

/// Clave de comparacion de rutas: se arma con los componentes de la
/// plataforma, asi que ignora separadores repetidos o finales y, en Windows,
/// tampoco distingue mayusculas ni el tipo de separador.
pub(crate) fn clave_ruta(ruta: &str) -> String {
    let componentes: Vec<String> = std::path::Path::new(ruta)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let clave = componentes.join("\0");
    if cfg!(windows) {
        clave.to_lowercase()
    } else {
        clave
    }
}

/// Nombre de rama aceptable como referencia de git.
pub(crate) fn rama_valida(rama: &str) -> bool {
    !rama.is_empty()
        && !rama.starts_with(['-', '+', '/', '.'])
        && !rama.ends_with(['/', '.'])
        && !rama.ends_with(".lock")
        && rama != "HEAD"
        && !rama.contains("..")
        && !rama.contains("@{")
        && !rama.contains("//")
        && rama != "@"
        && !rama
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
        && rama.split('/').all(|parte| {
            !parte.starts_with('.') && !parte.ends_with('.') && !parte.ends_with(".lock")
        })
}

/// Hash de commit: hexadecimal de 40 (SHA-1) o 64 (SHA-256) caracteres.
fn commit_valido(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Decide que eventos produce un comando. No muta, no hace I/O, no lee el reloj.
pub fn decidir(
    estado: &Estado,
    comando: &Comando,
    ahora: Instante,
) -> Result<Vec<Evento>, ErrorDecision> {
    decidir_con_historico(estado, &HistoricoDecision::default(), comando, ahora)
}

/// Igual que `decidir`, pero consulta `historico` cuando el comando refiere a
/// un turno o aprobacion ya cerrados que no estan en `estado`.
pub fn decidir_con_historico(
    estado: &Estado,
    historico: &HistoricoDecision,
    comando: &Comando,
    ahora: Instante,
) -> Result<Vec<Evento>, ErrorDecision> {
    use ErrorDecision as E;
    // Error para un turno ausente de `estado`: cerrado si hay historico, si no inexistente.
    let turno_ausente = |id: TurnoId, si_cerrado: ErrorDecision| {
        if historico.turno.is_some() {
            si_cerrado
        } else {
            E::TurnoNoExiste(id)
        }
    };
    match comando {
        Comando::CrearProyecto { id, nombre, ruta } => {
            if estado.proyectos.contains_key(id) {
                return Err(E::ProyectoYaExiste(*id));
            }
            if vacio(nombre) {
                return Err(E::NombreVacio { campo: "nombre" });
            }
            if vacio(ruta) {
                return Err(E::RutaVacia { campo: "ruta" });
            }
            Ok(vec![Evento::ProyectoCreado {
                proyecto: Proyecto {
                    id: *id,
                    nombre: nombre.clone(),
                    ruta: ruta.clone(),
                },
            }])
        }
        Comando::CrearHilo {
            id,
            proyecto,
            titulo,
            proveedor,
        } => {
            if vacio(titulo) {
                return Err(E::NombreVacio { campo: "titulo" });
            }
            if vacio(proveedor) {
                return Err(E::NombreVacio { campo: "proveedor" });
            }
            if !estado.proyectos.contains_key(proyecto) {
                return Err(E::ProyectoNoExiste(*proyecto));
            }
            if estado.hilos.contains_key(id) {
                return Err(E::HiloYaExiste(*id));
            }
            Ok(vec![Evento::HiloCreado {
                hilo: Hilo {
                    id: *id,
                    proyecto: *proyecto,
                    titulo: titulo.clone(),
                    proveedor: proveedor.clone(),
                    estado: EstadoHilo::Inactivo,
                },
            }])
        }
        Comando::EnviarMensajeUsuario {
            id,
            hilo,
            contenido,
        } => {
            if !estado.hilos.contains_key(hilo) {
                return Err(E::HiloNoExiste(*hilo));
            }
            if vacio(contenido) {
                return Err(E::ContenidoVacio { campo: "contenido" });
            }
            Ok(vec![Evento::MensajeAgregado {
                mensaje: Mensaje {
                    id: *id,
                    hilo: *hilo,
                    turno: None,
                    rol: Rol::Usuario,
                    contenido: contenido.clone(),
                    creado: ahora,
                },
            }])
        }
        Comando::IniciarTurno { id, hilo } => {
            if !estado.hilos.contains_key(hilo) {
                return Err(E::HiloNoExiste(*hilo));
            }
            if estado.turnos.contains_key(id) || historico.turno.is_some() {
                return Err(E::TurnoYaExiste(*id));
            }
            if estado.turno_activo(*hilo).is_some() {
                return Err(E::TurnoActivoEnHilo(*hilo));
            }
            Ok(vec![Evento::TurnoIniciado {
                turno: Turno {
                    id: *id,
                    hilo: *hilo,
                    estado: EstadoTurno::Corriendo,
                    inicio: ahora,
                    fin: None,
                },
            }])
        }
        Comando::AgregarSalidaAsistente {
            id,
            turno,
            contenido,
        } => {
            if !estado.turnos.contains_key(turno) {
                return Err(turno_ausente(*turno, E::TurnoNoCorriendo(*turno)));
            }
            let t = turno_corriendo(estado, *turno, E::TurnoNoCorriendo(*turno))?;
            if vacio(contenido) {
                return Err(E::ContenidoVacio { campo: "contenido" });
            }
            Ok(vec![Evento::MensajeAgregado {
                mensaje: Mensaje {
                    id: *id,
                    hilo: t.hilo,
                    turno: Some(*turno),
                    rol: Rol::Asistente,
                    contenido: contenido.clone(),
                    creado: ahora,
                },
            }])
        }
        Comando::PedirAprobacion {
            id,
            turno,
            descripcion,
        } => {
            if !estado.turnos.contains_key(turno) && historico.turno.is_none() {
                return Err(E::TurnoNoExiste(*turno));
            }
            if estado.aprobaciones.contains_key(id) || historico.aprobacion.is_some() {
                return Err(E::AprobacionYaExiste(*id));
            }
            if !estado.turnos.contains_key(turno) {
                return Err(E::TurnoNoCorriendo(*turno));
            }
            turno_corriendo(estado, *turno, E::TurnoNoCorriendo(*turno))?;
            if vacio(descripcion) {
                return Err(E::ContenidoVacio {
                    campo: "descripcion",
                });
            }
            Ok(vec![Evento::AprobacionSolicitada {
                aprobacion: Aprobacion {
                    id: *id,
                    turno: *turno,
                    descripcion: descripcion.clone(),
                    estado: EstadoAprobacion::Pendiente,
                },
            }])
        }
        Comando::ResolverAprobacion { id, aprobada } => {
            let Some(a) = estado.aprobaciones.get(id) else {
                return Err(if historico.aprobacion.is_some() {
                    E::AprobacionYaResuelta(*id)
                } else {
                    E::AprobacionNoExiste(*id)
                });
            };
            if a.estado != EstadoAprobacion::Pendiente {
                return Err(E::AprobacionYaResuelta(*id));
            }
            Ok(vec![Evento::AprobacionResuelta {
                aprobacion: *id,
                turno: a.turno,
                estado: if *aprobada {
                    EstadoAprobacion::Aprobada
                } else {
                    EstadoAprobacion::Rechazada
                },
            }])
        }
        Comando::TerminarTurno { turno, exito } => {
            if !estado.turnos.contains_key(turno) {
                return Err(turno_ausente(*turno, E::TurnoYaTerminado(*turno)));
            }
            let t = turno_corriendo(estado, *turno, E::TurnoYaTerminado(*turno))?;
            Ok(vec![Evento::TurnoTerminado {
                turno: *turno,
                hilo: t.hilo,
                estado: if *exito {
                    EstadoTurno::Completado
                } else {
                    EstadoTurno::Fallido
                },
                fin: ahora,
            }])
        }
        Comando::CancelarTurno { turno } => {
            cerrar_turno_activo(estado, historico, *turno, EstadoTurno::Cancelado, ahora)
        }
        Comando::InterrumpirTurno { turno } => {
            cerrar_turno_activo(estado, historico, *turno, EstadoTurno::Interrumpido, ahora)
        }
        Comando::ActualizarCuota {
            proveedor,
            usado_pct,
            ventana,
            reinicio,
            agotada,
            costo_usd,
        } => {
            let clave = normalizar_proveedor(proveedor);
            if clave.is_empty() {
                return Err(E::NombreVacio { campo: "proveedor" });
            }
            if let Some(p) = usado_pct
                && *p > 100
            {
                return Err(E::PorcentajeInvalido(*p));
            }
            if let Some(c) = costo_usd
                && (!c.is_finite() || *c < 0.0)
            {
                return Err(E::CostoInvalido);
            }
            let previa = estado.cuotas.get(&clave);
            let cuota = fusionar_cuota(
                previa,
                EstadoCuota {
                    proveedor: clave,
                    usado_pct: *usado_pct,
                    ventana: ventana.clone(),
                    reinicio: *reinicio,
                    agotada: *agotada,
                    costo_usd: *costo_usd,
                    actualizado: ahora,
                },
            );
            let cruza =
                sobre_umbral(cuota.usado_pct) && !previa.is_some_and(|p| sobre_umbral(p.usado_pct));
            let se_agota = cuota.agotada && !previa.is_some_and(|p| p.agotada);
            let mut eventos = vec![Evento::CuotaActualizada {
                cuota: cuota.clone(),
            }];
            if cruza || se_agota {
                eventos.push(Evento::AvisoCuota {
                    cuota,
                    umbral_pct: UMBRAL_AVISO_CUOTA_PCT,
                });
            }
            Ok(eventos)
        }
        Comando::AsignarWorktree { hilo, ruta, rama } => {
            if !estado.hilos.contains_key(hilo) {
                return Err(E::HiloNoExiste(*hilo));
            }
            if vacio(ruta) {
                return Err(E::RutaVacia { campo: "ruta" });
            }
            if vacio(rama) {
                return Err(E::NombreVacio { campo: "rama" });
            }
            if !ruta_worktree_valida(ruta) {
                return Err(E::WorktreeInvalido { campo: "ruta" });
            }
            if !rama_valida(rama) {
                return Err(E::WorktreeInvalido { campo: "rama" });
            }
            if estado.hilos_con_worktree.contains(hilo) {
                return Err(E::WorktreeYaAsignado(*hilo));
            }
            if estado.rutas_asignadas.contains(&clave_ruta(ruta)) {
                return Err(E::WorktreeRutaEnUso(ruta.clone()));
            }
            if estado.ramas_asignadas.contains(rama) {
                return Err(E::WorktreeRamaEnUso(rama.clone()));
            }
            Ok(vec![Evento::WorktreeAsignado {
                worktree: WorktreeHilo {
                    hilo: *hilo,
                    ruta: ruta.clone(),
                    rama: rama.clone(),
                },
            }])
        }
        Comando::RegistrarCheckpoint {
            turno,
            numero,
            referencia,
            commit,
        } => {
            let Some(t) = estado.turnos.get(turno) else {
                return Err(turno_ausente(*turno, E::TurnoYaTerminado(*turno)));
            };
            if t.estado.es_terminal() {
                return Err(E::TurnoYaTerminado(*turno));
            }
            if !matches!(
                t.estado,
                EstadoTurno::Corriendo | EstadoTurno::EsperandoAprobacion
            ) {
                return Err(E::TurnoNoCorriendo(*turno));
            }
            if estado.turnos_con_checkpoint.contains(turno) {
                return Err(E::CheckpointYaRegistrado(*turno));
            }
            if *referencia != referencia_esperada(t.hilo, *numero) {
                return Err(E::CheckpointInvalido {
                    campo: "referencia",
                });
            }
            if !commit_valido(commit) {
                return Err(E::CheckpointInvalido { campo: "commit" });
            }
            Ok(vec![Evento::CheckpointRegistrado {
                checkpoint: CheckpointTurno {
                    turno: *turno,
                    hilo: t.hilo,
                    numero: *numero,
                    referencia: referencia.clone(),
                    commit: commit.clone(),
                },
            }])
        }
    }
}

/// Rechaza las aprobaciones pendientes del turno y lo termina en el estado `cierre`.
fn cerrar_turno_activo(
    estado: &Estado,
    historico: &HistoricoDecision,
    turno: TurnoId,
    cierre: EstadoTurno,
    ahora: Instante,
) -> Result<Vec<Evento>, ErrorDecision> {
    let Some(t) = estado.turnos.get(&turno) else {
        return Err(if historico.turno.is_some() {
            ErrorDecision::TurnoYaTerminado(turno)
        } else {
            ErrorDecision::TurnoNoExiste(turno)
        });
    };
    if t.estado.es_terminal() {
        return Err(ErrorDecision::TurnoYaTerminado(turno));
    }
    let mut eventos: Vec<Evento> = estado
        .aprobaciones
        .values()
        .filter(|a| a.turno == turno && a.estado == EstadoAprobacion::Pendiente)
        .map(|a| Evento::AprobacionResuelta {
            aprobacion: a.id,
            turno,
            estado: EstadoAprobacion::Rechazada,
        })
        .collect();
    eventos.push(Evento::TurnoTerminado {
        turno,
        hilo: t.hilo,
        estado: cierre,
        fin: ahora,
    });
    Ok(eventos)
}

/// Turno existente y en `Corriendo`; si esta terminal devuelve `si_terminal`.
fn turno_corriendo(
    estado: &Estado,
    id: TurnoId,
    si_terminal: ErrorDecision,
) -> Result<&Turno, ErrorDecision> {
    let t = estado
        .turnos
        .get(&id)
        .ok_or(ErrorDecision::TurnoNoExiste(id))?;
    if t.estado.es_terminal() {
        return Err(si_terminal);
    }
    if t.estado != EstadoTurno::Corriendo {
        return Err(ErrorDecision::TurnoNoCorriendo(id));
    }
    Ok(t)
}

/// Proyecta un evento sobre el estado en memoria.
pub fn aplicar(estado: &mut Estado, evento: &Evento) {
    match evento {
        Evento::ProyectoCreado { proyecto } => {
            estado.proyectos.insert(proyecto.id, proyecto.clone());
        }
        Evento::HiloCreado { hilo } => {
            estado.hilos.insert(hilo.id, hilo.clone());
        }
        Evento::MensajeAgregado { .. } => {}
        Evento::TurnoIniciado { turno } => {
            if let Some(h) = estado.hilos.get_mut(&turno.hilo) {
                h.estado = EstadoHilo::Ocupado;
            }
            estado.turnos.insert(turno.id, turno.clone());
        }
        Evento::AprobacionSolicitada { aprobacion } => {
            if let Some(t) = estado.turnos.get_mut(&aprobacion.turno) {
                t.estado = EstadoTurno::EsperandoAprobacion;
            }
            estado
                .aprobaciones
                .insert(aprobacion.id, aprobacion.clone());
        }
        Evento::AprobacionResuelta {
            aprobacion, turno, ..
        } => {
            // La aprobacion resuelta deja la memoria; su historial queda en el almacen.
            estado.aprobaciones.remove(aprobacion);
            if let Some(t) = estado.turnos.get_mut(turno)
                && t.estado == EstadoTurno::EsperandoAprobacion
            {
                t.estado = EstadoTurno::Corriendo;
            }
        }
        Evento::TurnoTerminado { turno, hilo, .. } => {
            // El turno terminado deja la memoria; su historial queda en el almacen.
            estado.turnos.remove(turno);
            estado.turnos_con_checkpoint.remove(turno);
            if let Some(h) = estado.hilos.get_mut(hilo) {
                h.estado = EstadoHilo::Inactivo;
            }
        }
        Evento::WorktreeAsignado { worktree } => {
            estado.hilos_con_worktree.insert(worktree.hilo);
            estado.rutas_asignadas.insert(clave_ruta(&worktree.ruta));
            estado.ramas_asignadas.insert(worktree.rama.clone());
        }
        Evento::CheckpointRegistrado { checkpoint } => {
            if estado.turnos.contains_key(&checkpoint.turno) {
                estado.turnos_con_checkpoint.insert(checkpoint.turno);
            }
        }
        Evento::CuotaActualizada { cuota } => {
            estado
                .cuotas
                .insert(normalizar_proveedor(&cuota.proveedor), cuota.clone());
        }
        Evento::AvisoCuota { .. } => {}
    }
}
