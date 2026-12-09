//! Coordinación entre `SesionAgente` y `Almacen` para un hilo.

use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aether_core::almacen::{Almacen, SesionGuardada};
use aether_core::dominio::{EstadoAprobacion, EstadoCuota, EstadoTurno, Instante, WorktreeHilo};
use aether_core::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision, Evento, decidir};
use aether_git::{GitError, Repo};
use aether_procesos::{MemoriaProceso, Terminacion};
use aether_proveedores::ModoEnvio;
use aether_proveedores::agente::{
    ConfigAgente, DecisionAgente, EventoAgente, IdAprobacion, LecturaCuota, OpcionesAprobacion,
    PasoAgente, RazonFinTurno, SesionAgente,
};

use crate::error::ErrorMotor;
use crate::preparacion::{ResultadoPreparacion, preparar_worktree};

/// Plazo de inactividad más corto admitido antes de cerrar el subproceso.
///
/// Cerrar antes invalidaría la caché de prompts del proveedor y encarecería
/// el siguiente turno más de lo que ahorra en memoria.
pub const PLAZO_INACTIVIDAD_MINIMO: Duration = Duration::from_secs(10 * 60);

/// Plazo de inactividad usado cuando el llamador no indica uno.
pub const PLAZO_INACTIVIDAD_DEFECTO: Duration = Duration::from_secs(15 * 60);

/// Máximo de solicitudes de aprobación retenidas en espera por defecto; coincide
/// con el máximo de aprobaciones pendientes de las sesiones de agente.
pub const MAX_APROBACIONES_EN_ESPERA: usize =
    aether_proveedores::claude::MAX_APROBACIONES_PENDIENTES;

/// Tamaño máximo en bytes del texto parcial acumulado antes de volcarlo al almacén.
pub const MAX_BYTES_BUFER_TEXTO: usize = 8 * 1024 * 1024;

/// Tipo con el que se guarda en el almacén la sesión de Claude Code.
const TIPO_SESION_CLAUDE: &str = "claude";
/// Tipo con el que se guarda en el almacén la sesión de un agente ACP.
const TIPO_SESION_ACP: &str = "acp";

/// Evento emitido por `MotorHilo` tras sincronizar la sesión del agente con el almacén.
#[derive(Clone, Debug, PartialEq)]
pub enum EventoMotor {
    /// Evento del agente reenviado para consumo en vivo.
    Agente(EventoAgente),
    /// Solicitud de aprobación ya registrada en el almacén con su identificador de dominio.
    AprobacionSolicitada {
        aprobacion: AprobacionId,
        turno: TurnoId,
        herramienta: String,
        descripcion: String,
        opciones: OpcionesAprobacion,
    },
    /// Cierre del turno ya reflejado en el almacén.
    TurnoFinalizado {
        turno: TurnoId,
        estado: EstadoTurno,
        razon: RazonFinTurno,
        mensaje_error: Option<String>,
    },
    /// El subproceso terminó sin `FinTurno` y el turno activo se cerró como fallido.
    TurnoAbortadoPorCaida { turno: TurnoId },
    /// Lectura de cuota del proveedor ya registrada en el almacén.
    CuotaActualizada { cuota: EstadoCuota },
    /// La cuota del proveedor cruzó el umbral de aviso o se agotó.
    AvisoCuota { cuota: EstadoCuota, umbral_pct: u8 },
}

/// Resultado de [`MotorHilo::procesar_salida`].
#[derive(Clone, Debug, PartialEq)]
pub enum Avance {
    /// Evento ya aplicado en el almacén.
    Evento(EventoMotor),
    /// Se procesó salida del agente que no produjo eventos.
    SinEvento,
    /// El agente cerró su salida y no queda nada por entregar.
    Fin,
}

/// Solicitud de aprobación recibida mientras otra sigue pendiente en el almacén.
struct SolicitudEnEspera {
    id: IdAprobacion,
    herramienta: String,
    descripcion: String,
    opciones: OpcionesAprobacion,
}

/// Estado del subproceso del agente vinculado al motor.
enum EstadoSesion {
    Activa(Box<SesionAgente>),
    /// El subproceso se cerró por inactividad en el límite de un turno.
    PausadaPorInactividad,
    /// El subproceso aún no se lanzó; se lanza con el primer mensaje.
    SinIniciar,
}

fn error_pausada() -> ErrorMotor {
    ErrorMotor::EstadoInvalido("la sesión está pausada por inactividad".to_owned())
}

fn error_sin_iniciar() -> ErrorMotor {
    ErrorMotor::EstadoInvalido("la sesión del agente aún no se inició".to_owned())
}

/// Error correspondiente a una sesión sin subproceso en marcha.
fn error_sin_subproceso(sesion: &EstadoSesion) -> ErrorMotor {
    match sesion {
        EstadoSesion::SinIniciar => error_sin_iniciar(),
        _ => error_pausada(),
    }
}

/// Opciones del modo worktree: cada hilo trabaja en su propio worktree de git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpcionesWorktree {
    /// Carpeta absoluta donde se crean los worktrees de los hilos (fuera del repo).
    pub directorio_base: PathBuf,
    /// Si es `true`, al crear el worktree de un hilo se ejecuta la preparación
    /// declarada en `.aether/setup.json` (copias y comandos). Con `false` no se
    /// lee ni se ejecuta nada.
    pub proyecto_de_confianza: bool,
}

/// Preparación pendiente de un worktree recién creado por este motor.
struct PreparacionPendiente {
    /// Raíz del checkout del usuario (origen de las copias).
    raiz_checkout: PathBuf,
    /// Raíz del worktree nuevo.
    raiz_worktree: PathBuf,
}

/// Estado del modo worktree de un motor.
struct ModoWorktree {
    directorio_base: PathBuf,
    /// Worktree del hilo, persistido o recién creado.
    worktree: Option<WorktreeHilo>,
    /// Directorio de trabajo del agente, una vez resuelto. Si está resuelto y
    /// no hay worktree, el proyecto no es un repo git.
    dir_trabajo: Option<PathBuf>,
    proyecto_de_confianza: bool,
    /// Preparación por ejecutar; solo existe tras crear el worktree y se
    /// consume al primer intento.
    preparacion_pendiente: Option<PreparacionPendiente>,
    /// Resultado de la preparación completada por este motor.
    preparacion: Option<ResultadoPreparacion>,
}

/// Forma en que se cierra un turno en el almacén.
#[derive(Clone, Copy)]
enum Cierre {
    Exito,
    Fallo,
    Cancelado,
}

/// Motor que conecta una `SesionAgente` con el `Almacen` compartido para un hilo.
///
/// Debe existir como máximo un `MotorHilo` activo por hilo. El motor valida el
/// estado del hilo al vincularse, pero no impide que otro motor se cree sobre el
/// mismo hilo; esa exclusividad debe garantizarla quien los crea.
pub struct MotorHilo {
    almacen: Arc<Mutex<Almacen>>,
    hilo: HiloId,
    /// Proveedor del hilo, usado como clave de cuota.
    proveedor: String,
    sesion: EstadoSesion,
    /// Configuración con la que se lanzó la sesión, para relanzarla tras una
    /// pausa por inactividad. `None` si la sesión se vinculó ya iniciada.
    config_base: Option<ConfigAgente>,
    /// Último identificador de sesión conocido, conservado durante la pausa.
    ultimo_session_id: Option<String>,
    /// Tipo con el que se guarda la sesión del hilo en el almacén.
    tipo_sesion: &'static str,
    /// Identificador de sesión que el almacén ya tiene guardado para el hilo.
    sesion_guardada: Option<String>,
    /// Ya se avisó de un fallo al guardar la sesión (se avisa una sola vez).
    fallo_guardado_avisado: bool,
    ultima_actividad: Instant,
    turno: Option<TurnoId>,
    /// Texto parcial del asistente aún no persistido.
    bufer_texto: String,
    a_agente: HashMap<AprobacionId, IdAprobacion>,
    a_dominio: HashMap<IdAprobacion, AprobacionId>,
    aprobaciones_en_espera: VecDeque<SolicitudEnEspera>,
    /// Tope de `aprobaciones_en_espera`; las que lo superan se deniegan.
    max_en_espera: usize,
    /// Eventos ya procesados que se entregan antes de leer de la sesión.
    salida: VecDeque<EventoMotor>,
    /// Modo worktree; `None` en el modo normal.
    modo_worktree: Option<ModoWorktree>,
}

/// Ejecuta `f` con el almacén bloqueado; el guard no sale de esta función síncrona.
fn con_almacen<T>(
    almacen: &Mutex<Almacen>,
    f: impl FnOnce(&mut Almacen) -> Result<T, ErrorMotor>,
) -> Result<T, ErrorMotor> {
    let mut guard = almacen
        .lock()
        .map_err(|_| ErrorMotor::EstadoInvalido("el almacén quedó envenenado".to_owned()))?;
    f(&mut guard)
}

/// Persiste el texto acumulado si tiene contenido y el turno sigue corriendo.
///
/// El texto solo se consume cuando queda confirmado (o es solo espacios); si el
/// turno no está en `Corriendo` se conserva para volcarlo más adelante.
fn volcar_texto(
    almacen: &mut Almacen,
    turno: TurnoId,
    texto: &mut String,
) -> Result<(), ErrorMotor> {
    if texto.trim().is_empty() {
        texto.clear();
        return Ok(());
    }
    let corriendo = almacen.estado().turno(turno).map(|t| t.estado) == Some(EstadoTurno::Corriendo);
    if corriendo {
        almacen.ejecutar(
            Comando::AgregarSalidaAsistente {
                id: MensajeId::nuevo(),
                turno,
                contenido: texto.clone(),
            },
            Instante::ahora(),
        )?;
        texto.clear();
    }
    Ok(())
}

/// Estado persistido de una aprobación perteneciente a algún turno del hilo.
fn estado_aprobacion_persistida(
    almacen: &Almacen,
    hilo: HiloId,
    aprobacion: AprobacionId,
) -> Result<Option<EstadoAprobacion>, ErrorMotor> {
    for turno in almacen.turnos_de_hilo(hilo)? {
        if let Some(x) = almacen
            .aprobaciones_de_turno(turno.id)?
            .into_iter()
            .find(|x| x.id == aprobacion)
        {
            return Ok(Some(x.estado));
        }
    }
    Ok(None)
}

/// Tipo de sesión guardada que corresponde a una configuración.
fn tipo_de_config(config: &ConfigAgente) -> &'static str {
    match config {
        ConfigAgente::Claude(_) => TIPO_SESION_CLAUDE,
        ConfigAgente::Acp(_) => TIPO_SESION_ACP,
    }
}

/// Completa `config` con la sesión guardada del hilo cuando puede reanudarse.
///
/// Solo Claude reanuda (`--resume`), solo con una sesión guardada del mismo
/// tipo y solo si la configuración no trae ya un `reanudar` explícito. ACP
/// siempre arranca una sesión nueva.
fn config_con_sesion_guardada(
    config: ConfigAgente,
    guardada: Option<SesionGuardada>,
) -> ConfigAgente {
    match (config, guardada) {
        (ConfigAgente::Claude(mut c), Some(g))
            if c.reanudar.is_none() && g.tipo == TIPO_SESION_CLAUDE =>
        {
            c.reanudar = Some(g.session_id);
            ConfigAgente::Claude(c)
        }
        (config, _) => config,
    }
}

/// Comprueba que el hilo exista y no tenga un turno activo; devuelve su proveedor.
fn validar_hilo(almacen: &Mutex<Almacen>, hilo: HiloId) -> Result<String, ErrorMotor> {
    con_almacen(almacen, |a| {
        let Some(h) = a.estado().hilo(hilo) else {
            return Err(ErrorDecision::HiloNoExiste(hilo).into());
        };
        if a.estado().turno_activo(hilo).is_some() {
            return Err(ErrorMotor::EstadoInvalido(format!(
                "el hilo {hilo} ya tiene un turno activo"
            )));
        }
        Ok(h.proveedor.clone())
    })
}

/// Instante de reinicio absoluto de una lectura: el reportado o `ahora + reintento`.
fn reinicio_de(lectura: &LecturaCuota, ahora: Instante) -> Option<Instante> {
    lectura.reinicio_ms.map(Instante).or_else(|| {
        lectura.reintentar_en_ms.map(|ms| {
            Instante(
                ahora
                    .0
                    .saturating_add(i64::try_from(ms).unwrap_or(i64::MAX)),
            )
        })
    })
}

/// Comprueba que se pueda crear un hilo con estos datos.
fn validar_creacion(
    almacen: &Mutex<Almacen>,
    proyecto: ProyectoId,
    titulo: &str,
    proveedor: &str,
) -> Result<(), ErrorMotor> {
    con_almacen(almacen, |a| {
        if a.estado().proyecto(proyecto).is_none() {
            return Err(ErrorDecision::ProyectoNoExiste(proyecto).into());
        }
        if titulo.trim().is_empty() {
            return Err(ErrorDecision::NombreVacio { campo: "titulo" }.into());
        }
        if proveedor.trim().is_empty() {
            return Err(ErrorDecision::NombreVacio { campo: "proveedor" }.into());
        }
        Ok(())
    })
}

/// Comprueba que el directorio base del modo worktree sea absoluto.
fn validar_directorio_base(opciones: &OpcionesWorktree) -> Result<(), ErrorMotor> {
    if !opciones.directorio_base.is_absolute() {
        return Err(ErrorMotor::EstadoInvalido(format!(
            "el directorio base de worktrees debe ser una ruta absoluta: {}",
            opciones.directorio_base.display()
        )));
    }
    Ok(())
}

/// Quita el prefijo verbatim `\\?\X:\` de una ruta de unidad (`X:\`).
///
/// Rechaza cualquier otro prefijo (`\\?\UNC\`, rutas UNC o de dispositivo): los
/// worktrees solo se admiten en rutas de unidad.
pub(crate) fn sin_prefijo_verbatim(ruta: &Path) -> Result<PathBuf, ErrorMotor> {
    let mut componentes = ruta.components();
    let Some(Component::Prefix(prefijo)) = componentes.clone().next() else {
        return Ok(ruta.to_path_buf());
    };
    componentes.next();
    let unidad = match prefijo.kind() {
        Prefix::Disk(_) => return Ok(ruta.to_path_buf()),
        Prefix::VerbatimDisk(letra) => char::from(letra),
        _ => {
            return Err(ErrorMotor::EstadoInvalido(format!(
                "ruta no admitida para worktrees (solo rutas de unidad): {}",
                ruta.display()
            )));
        }
    };
    let mut limpia = PathBuf::from(format!("{unidad}:\\"));
    for c in componentes {
        if !matches!(c, Component::RootDir) {
            limpia.push(c);
        }
    }
    Ok(limpia)
}

/// Igualdad de un componente de ruta; sin distinguir mayúsculas en Windows.
fn mismo_componente(a: Component<'_>, b: Component<'_>) -> bool {
    if cfg!(windows) {
        a.as_os_str().to_string_lossy().to_lowercase()
            == b.as_os_str().to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Ruta de `ruta` relativa a `raiz` si está dentro de ella (o es ella misma),
/// comparando componentes; sin distinguir mayúsculas en Windows.
pub(crate) fn relativa_a(ruta: &Path, raiz: &Path) -> Option<PathBuf> {
    let mut resto = ruta.components();
    for r in raiz.components() {
        let c = resto.next()?;
        if !mismo_componente(c, r) {
            return None;
        }
    }
    Some(resto.collect())
}

/// Indica si dos rutas designan la misma ubicación tras normalizar separadores
/// (y mayúsculas en Windows).
pub(crate) fn misma_ruta(a: &Path, b: &Path) -> bool {
    relativa_a(a, b).is_some_and(|r| r.as_os_str().is_empty())
}

/// Ruta canónica sin prefijo verbatim.
fn canonica(ruta: &Path) -> Result<PathBuf, ErrorMotor> {
    let c = std::fs::canonicalize(ruta).map_err(|e| {
        ErrorMotor::EstadoInvalido(format!("no se pudo resolver {}: {e}", ruta.display()))
    })?;
    sin_prefijo_verbatim(&c)
}

/// Forma canónica prevista de `ruta` antes de crearla: la del ancestro más
/// cercano que existe más el resto. `None` si no puede preverse.
fn canonica_prevista(ruta: &Path) -> Option<PathBuf> {
    let existente = ruta.ancestors().find(|a| a.exists())?;
    let resto = ruta.strip_prefix(existente).ok()?;
    if !resto
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(canonica(existente).ok()?.join(resto))
}

/// Rechaza un directorio base situado dentro de la raíz del repo.
fn rechazar_dentro_del_repo(base: &Path, raiz: &Path) -> Result<(), ErrorMotor> {
    if relativa_a(base, raiz).is_some() {
        return Err(ErrorMotor::EstadoInvalido(format!(
            "el directorio base de worktrees ({}) no puede estar dentro del repositorio ({})",
            base.display(),
            raiz.display()
        )));
    }
    Ok(())
}

/// Resuelve de forma léxica los componentes `.` y `..` de una ruta absoluta.
fn normalizar_lexica(ruta: &Path) -> Result<PathBuf, ErrorMotor> {
    let mut limpia = PathBuf::new();
    for c in ruta.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !limpia.pop() {
                    return Err(ErrorMotor::EstadoInvalido(format!(
                        "el directorio base de worktrees sube por encima de la raíz: {}",
                        ruta.display()
                    )));
                }
            }
            otro => limpia.push(otro),
        }
    }
    Ok(limpia)
}

/// Crea el directorio base (si no está dentro del repo) y devuelve su forma canónica.
///
/// Nada se crea si no puede comprobarse antes que la base queda fuera del repo.
fn preparar_directorio_base(base: &Path, raiz: &Path) -> Result<PathBuf, ErrorMotor> {
    let base = normalizar_lexica(base)?;
    let prevista = canonica_prevista(&base).ok_or_else(|| {
        ErrorMotor::EstadoInvalido(format!(
            "no se pudo resolver el directorio base de worktrees {}",
            base.display()
        ))
    })?;
    rechazar_dentro_del_repo(&prevista, raiz)?;
    std::fs::create_dir_all(&base).map_err(|e| {
        ErrorMotor::EstadoInvalido(format!(
            "no se pudo crear el directorio base de worktrees {}: {e}",
            base.display()
        ))
    })?;
    let canon = canonica(&base)?;
    rechazar_dentro_del_repo(&canon, raiz)?;
    Ok(canon)
}

/// Error de git del modo worktree que no procede de un comando.
fn error_git(mensaje: String) -> ErrorMotor {
    ErrorMotor::Git(GitError::Salida(mensaje))
}

/// Ruta canónica sin prefijo verbatim; los fallos se informan como errores de git.
fn canonica_git(ruta: &Path) -> Result<PathBuf, ErrorMotor> {
    let c = std::fs::canonicalize(ruta).map_err(GitError::Io)?;
    sin_prefijo_verbatim(&c)
}

/// Indica si el fallo de `git rev-parse` dice de forma inequívoca que la carpeta
/// no está dentro de ningún repo git.
fn no_es_repo(error: &GitError) -> bool {
    matches!(
        error,
        GitError::Comando {
            codigo: Some(128),
            stderr,
            ..
        } if stderr.contains("not a git repository (or any ")
    )
}

/// Abre el worktree del hilo y comprueba que git lo resuelve exactamente a su ruta
/// (y no a un repo que lo contenga).
fn abrir_worktree(wt: &WorktreeHilo) -> Result<Repo, ErrorMotor> {
    let ruta = Path::new(&wt.ruta);
    let repo = Repo::abrir(ruta)?;
    if !misma_ruta(&canonica_git(repo.raiz())?, &canonica_git(ruta)?) {
        return Err(error_git(format!(
            "la carpeta del worktree {} ya no es la raíz de un worktree (git la resuelve a {})",
            wt.ruta,
            repo.raiz().display()
        )));
    }
    Ok(repo)
}

/// Comprueba que el worktree persistido sea un worktree del repo del proyecto
/// con la rama asignada.
fn verificar_worktree_persistido(proyecto: &Repo, wt: &WorktreeHilo) -> Result<(), ErrorMotor> {
    abrir_worktree(wt)?;
    let ruta = canonica_git(Path::new(&wt.ruta))?;
    let listado = proyecto.listar_worktrees()?.into_iter().any(|w| {
        w.rama.as_deref() == Some(wt.rama.as_str())
            && canonica_git(&w.ruta).is_ok_and(|c| misma_ruta(&c, &ruta))
    });
    if !listado {
        return Err(error_git(format!(
            "{} no figura como worktree de la rama {} en el repo del proyecto",
            wt.ruta, wt.rama
        )));
    }
    Ok(())
}

/// Deshace un worktree recién creado por este motor: lo quita y borra su rama.
fn deshacer_worktree(repo: &Repo, ruta: &Path, rama: &str) -> Result<(), GitError> {
    repo.eliminar_worktree(ruta, false)?;
    repo.eliminar_rama(rama)
}

/// Subcarpeta del proyecto relativa a la raíz de su repo.
fn subcarpeta_del_proyecto(repo: &Repo, proyecto: &Path) -> Result<(PathBuf, PathBuf), ErrorMotor> {
    let raiz = canonica(repo.raiz())?;
    let proyecto = canonica(proyecto)?;
    let rel = relativa_a(&proyecto, &raiz).ok_or_else(|| {
        ErrorMotor::EstadoInvalido(format!(
            "el proyecto {} no está dentro de la raíz de su repositorio {}",
            proyecto.display(),
            raiz.display()
        ))
    })?;
    Ok((raiz, rel))
}

/// Sustituye el directorio de trabajo de la configuración del agente.
fn fijar_cwd(config: &mut ConfigAgente, cwd: &Path) {
    match config {
        ConfigAgente::Claude(c) => c.cwd = Some(cwd.to_path_buf()),
        ConfigAgente::Acp(c) => c.cwd = Some(cwd.to_path_buf()),
    }
}

impl MotorHilo {
    fn nuevo(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        proveedor: String,
        sesion: SesionAgente,
        config_base: Option<ConfigAgente>,
    ) -> Self {
        Self::con_estado(
            almacen,
            hilo,
            proveedor,
            EstadoSesion::Activa(Box::new(sesion)),
            config_base,
            None,
        )
    }

    fn con_estado(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        proveedor: String,
        sesion: EstadoSesion,
        config_base: Option<ConfigAgente>,
        modo_worktree: Option<ModoWorktree>,
    ) -> Self {
        let tipo_sesion = match (&config_base, &sesion) {
            (Some(config), _) => tipo_de_config(config),
            // Sin configuración, el tipo lo da la propia sesión.
            (None, EstadoSesion::Activa(s)) if s.es_claude() => TIPO_SESION_CLAUDE,
            (None, _) => TIPO_SESION_ACP,
        };
        // Lo ya guardado evita reescribir el mismo id; un fallo al leer solo
        // provoca una escritura de más.
        let sesion_guardada = con_almacen(&almacen, |a| Ok(a.sesion_de_hilo(hilo)?))
            .ok()
            .flatten()
            .filter(|g| g.tipo == tipo_sesion)
            .map(|g| g.session_id);
        let mut motor = Self {
            almacen,
            hilo,
            proveedor,
            sesion,
            config_base,
            ultimo_session_id: None,
            tipo_sesion,
            sesion_guardada,
            fallo_guardado_avisado: false,
            ultima_actividad: Instant::now(),
            turno: None,
            bufer_texto: String::new(),
            a_agente: HashMap::new(),
            a_dominio: HashMap::new(),
            aprobaciones_en_espera: VecDeque::new(),
            max_en_espera: MAX_APROBACIONES_EN_ESPERA,
            salida: VecDeque::new(),
            modo_worktree,
        };
        motor.guardar_sesion();
        motor
    }

    /// Guarda en el almacén el identificador de la sesión activa si es nuevo
    /// o cambió. Un fallo al guardar se ignora: no debe romper el turno y se
    /// reintenta en la siguiente ocasión.
    fn guardar_sesion(&mut self) {
        let Some(id) = self.sesion_ref().and_then(|s| s.session_id()) else {
            return;
        };
        if self.sesion_guardada.as_deref() == Some(id) {
            return;
        }
        let id = id.to_owned();
        let (hilo, tipo) = (self.hilo, self.tipo_sesion);
        let guardado = con_almacen(&self.almacen, |a| {
            Ok(a.guardar_sesion_hilo(hilo, tipo, &id, Instante::ahora())?)
        });
        match guardado {
            Ok(()) => self.sesion_guardada = Some(id),
            Err(e) if !self.fallo_guardado_avisado => {
                self.fallo_guardado_avisado = true;
                eprintln!("no se pudo guardar la sesión del hilo {hilo}: {e}");
            }
            Err(_) => {}
        }
    }

    /// Ajusta cuántas solicitudes de aprobación puede retener el motor en
    /// espera mientras otra sigue pendiente (por defecto
    /// `MAX_APROBACIONES_EN_ESPERA`, que es también el valor máximo). Las que
    /// superan el tope se deniegan y se informan como rechazadas.
    pub fn con_max_aprobaciones_en_espera(mut self, maximo: usize) -> Self {
        self.max_en_espera = maximo.min(MAX_APROBACIONES_EN_ESPERA);
        self
    }

    /// Crea un hilo nuevo en el almacén e inicia su sesión de agente.
    pub async fn crear_e_iniciar(
        almacen: Arc<Mutex<Almacen>>,
        proyecto: ProyectoId,
        titulo: impl Into<String>,
        proveedor: impl Into<String>,
        config: ConfigAgente,
    ) -> Result<Self, ErrorMotor> {
        let titulo = titulo.into();
        let proveedor = proveedor.into();
        validar_creacion(&almacen, proyecto, &titulo, &proveedor)?;

        let mut sesion = SesionAgente::iniciar(config.clone()).await?;
        let hilo = HiloId::nuevo();
        let creado = con_almacen(&almacen, |a| {
            a.ejecutar(
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo,
                    proveedor: proveedor.clone(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        });
        if let Err(e) = creado {
            let _ = sesion.cancelar().await;
            return Err(e);
        }
        Ok(Self::nuevo(almacen, hilo, proveedor, sesion, Some(config)))
    }

    /// Inicia una sesión de agente vinculada a un hilo ya existente en el almacén.
    ///
    /// Con Claude y sin `reanudar` explícito, continúa la sesión del CLI
    /// guardada para el hilo (`--resume`); ACP siempre arranca una nueva.
    pub async fn iniciar(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        config: ConfigAgente,
    ) -> Result<Self, ErrorMotor> {
        validar_hilo(&almacen, hilo)?;
        let guardada = con_almacen(&almacen, |a| Ok(a.sesion_de_hilo(hilo)?))?;
        let config = config_con_sesion_guardada(config, guardada);
        let mut sesion = SesionAgente::iniciar(config.clone()).await?;
        // El hilo pudo cambiar mientras arrancaba el subproceso.
        let proveedor = match validar_hilo(&almacen, hilo) {
            Ok(p) => p,
            Err(e) => {
                let _ = sesion.cancelar().await;
                return Err(e);
            }
        };
        Ok(Self::nuevo(almacen, hilo, proveedor, sesion, Some(config)))
    }

    /// Crea un hilo nuevo en modo worktree sin lanzar nada.
    ///
    /// El worktree del hilo se crea (o adopta) y el agente se lanza dentro de él
    /// con el primer mensaje; si el proyecto no es un repo git, el agente corre
    /// en la carpeta del proyecto sin worktree ni checkpoints.
    pub fn crear_con_worktree(
        almacen: Arc<Mutex<Almacen>>,
        proyecto: ProyectoId,
        titulo: impl Into<String>,
        proveedor: impl Into<String>,
        config: ConfigAgente,
        opciones: OpcionesWorktree,
    ) -> Result<Self, ErrorMotor> {
        let titulo = titulo.into();
        let proveedor = proveedor.into();
        validar_directorio_base(&opciones)?;
        validar_creacion(&almacen, proyecto, &titulo, &proveedor)?;
        let hilo = HiloId::nuevo();
        con_almacen(&almacen, |a| {
            a.ejecutar(
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo,
                    proveedor: proveedor.clone(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        Ok(Self::con_estado(
            almacen,
            hilo,
            proveedor,
            EstadoSesion::SinIniciar,
            Some(config),
            Some(ModoWorktree {
                directorio_base: opciones.directorio_base,
                worktree: None,
                dir_trabajo: None,
                proyecto_de_confianza: opciones.proyecto_de_confianza,
                preparacion_pendiente: None,
                preparacion: None,
            }),
        ))
    }

    /// Prepara un motor en modo worktree para un hilo existente sin lanzar nada.
    ///
    /// Si el hilo ya tiene worktree persistido, se reutiliza.
    pub fn preparar_con_worktree(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        config: ConfigAgente,
        opciones: OpcionesWorktree,
    ) -> Result<Self, ErrorMotor> {
        validar_directorio_base(&opciones)?;
        let proveedor = validar_hilo(&almacen, hilo)?;
        let worktree = con_almacen(&almacen, |a| Ok(a.worktree_de_hilo(hilo)?))?;
        Ok(Self::con_estado(
            almacen,
            hilo,
            proveedor,
            EstadoSesion::SinIniciar,
            Some(config),
            Some(ModoWorktree {
                directorio_base: opciones.directorio_base,
                worktree,
                dir_trabajo: None,
                proyecto_de_confianza: opciones.proyecto_de_confianza,
                preparacion_pendiente: None,
                preparacion: None,
            }),
        ))
    }

    /// Vincula una `SesionAgente` ya iniciada a un hilo existente en el almacén.
    pub fn desde_sesion(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        sesion: SesionAgente,
    ) -> Result<Self, ErrorMotor> {
        let proveedor = validar_hilo(&almacen, hilo)?;
        Ok(Self::nuevo(almacen, hilo, proveedor, sesion, None))
    }

    /// Registra el mensaje del usuario, inicia el turno en el almacén y lo envía a la sesión.
    ///
    /// Si la sesión está pausada por inactividad, antes la relanza reanudando
    /// la sesión previa cuando el proveedor lo admite (`--resume` en Claude
    /// Code); en otro caso devuelve `ErrorMotor::EstadoInvalido`.
    ///
    /// En modo worktree, antes del turno resuelve el directorio de trabajo
    /// (creando el worktree del hilo en el primer mensaje), guarda un
    /// checkpoint git y lo registra junto con el mensaje y el turno.
    pub async fn enviar_mensaje(
        &mut self,
        contenido: impl Into<String>,
    ) -> Result<TurnoId, ErrorMotor> {
        let contenido = contenido.into();
        if self.modo_worktree.is_some() {
            return self.enviar_mensaje_worktree(contenido).await;
        }
        if matches!(self.sesion, EstadoSesion::PausadaPorInactividad) {
            self.reanudar(&contenido).await?;
        }
        let hilo = self.hilo;
        let turno = TurnoId::nuevo();
        let sesion_ocupada = self.sesion_ref().is_some_and(|s| s.turno_activo());
        let turno_local = self.turno.is_some();
        con_almacen(&self.almacen, |a| {
            if turno_local || a.estado().turno_activo(hilo).is_some() {
                return Err(ErrorDecision::TurnoActivoEnHilo(hilo).into());
            }
            if sesion_ocupada {
                return Err(ErrorMotor::EstadoInvalido(
                    "la sesión aún no terminó el turno anterior".to_owned(),
                ));
            }
            // Mensaje y turno se confirman juntos: nunca queda un mensaje sin turno.
            a.ejecutar_varios(
                &[
                    Comando::EnviarMensajeUsuario {
                        id: MensajeId::nuevo(),
                        hilo,
                        contenido: contenido.clone(),
                    },
                    Comando::IniciarTurno { id: turno, hilo },
                ],
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        self.turno = Some(turno);
        self.enviar_a_sesion(turno, contenido).await
    }

    /// Envía el mensaje del turno ya registrado a la sesión activa.
    async fn enviar_a_sesion(
        &mut self,
        turno: TurnoId,
        contenido: String,
    ) -> Result<TurnoId, ErrorMotor> {
        let envio = match &mut self.sesion {
            EstadoSesion::Activa(sesion) => sesion
                .enviar_mensaje(contenido, ModoEnvio::Seguir)
                .await
                .map_err(ErrorMotor::Agente),
            otro => Err(error_sin_subproceso(otro)),
        };
        if let Err(e) = envio {
            // Si el cierre falla, el turno sigue activo y se informa ese error.
            self.cerrar_turno(Cierre::Fallo)?;
            return Err(e);
        }
        self.ultima_actividad = Instant::now();
        Ok(turno)
    }

    /// Flujo de `enviar_mensaje` en modo worktree.
    ///
    /// Nada se crea ni se lanza si el mensaje no es válido. Si el checkpoint
    /// falla no se registra nada ni se lanza el agente. El lock del almacén no
    /// se retiene durante git ni durante el arranque del subproceso.
    async fn enviar_mensaje_worktree(&mut self, contenido: String) -> Result<TurnoId, ErrorMotor> {
        let hilo = self.hilo;
        self.validar_envio(&contenido)?;
        self.resolver_directorio()?;
        self.ejecutar_preparacion().await?;
        let lanzar = match &self.sesion {
            EstadoSesion::Activa(_) => None,
            EstadoSesion::SinIniciar => {
                let base = self.config_base.clone().ok_or_else(|| {
                    ErrorMotor::EstadoInvalido(
                        "sin configuración para iniciar la sesión".to_owned(),
                    )
                })?;
                // Continúa la sesión guardada del hilo, si la hay.
                let guardada = con_almacen(&self.almacen, |a| Ok(a.sesion_de_hilo(hilo)?))?;
                Some(config_con_sesion_guardada(base, guardada))
            }
            EstadoSesion::PausadaPorInactividad => Some(self.config_reanudar()?),
        };
        // Justo antes de crear la ref: si ya hay un turno activo no se crea nada.
        self.validar_envio(&contenido)?;
        let checkpoint = match self.worktree() {
            Some(wt) => {
                let repo = abrir_worktree(wt)?;
                let cp = repo.guardar_checkpoint(&hilo.to_string())?;
                Some((repo, cp))
            }
            None => None,
        };
        // Si el turno no llega a registrarse, la ref recién creada se borra.
        let descartar_checkpoint =
            |checkpoint: &Option<(Repo, aether_git::Checkpoint)>| match checkpoint {
                Some((repo, cp)) => repo.eliminar_checkpoint(cp),
                None => Ok(()),
            };
        let mut nueva = match lanzar {
            Some(config) => match SesionAgente::iniciar(config).await {
                Ok(s) => Some(s),
                Err(e) => {
                    let e = ErrorMotor::from(e);
                    return Err(e.con_limpieza(descartar_checkpoint(&checkpoint)));
                }
            },
            None => None,
        };

        let turno = TurnoId::nuevo();
        let mut comandos = vec![
            Comando::EnviarMensajeUsuario {
                id: MensajeId::nuevo(),
                hilo,
                contenido: contenido.clone(),
            },
            Comando::IniciarTurno { id: turno, hilo },
        ];
        if let Some((_, cp)) = &checkpoint {
            comandos.push(Comando::RegistrarCheckpoint {
                turno,
                numero: cp.numero,
                referencia: cp.referencia.clone(),
                commit: cp.commit.clone(),
            });
        }
        let turno_local = self.turno.is_some();
        // Mensaje, turno y checkpoint se confirman juntos.
        let registro = con_almacen(&self.almacen, |a| {
            if turno_local || a.estado().turno_activo(hilo).is_some() {
                return Err(ErrorDecision::TurnoActivoEnHilo(hilo).into());
            }
            a.ejecutar_varios(&comandos, Instante::ahora())?;
            Ok(())
        });
        if let Err(e) = registro {
            if let Some(sesion) = nueva.as_mut() {
                let _ = sesion.cancelar().await;
            }
            return Err(e.con_limpieza(descartar_checkpoint(&checkpoint)));
        }
        if let Some(sesion) = nueva {
            self.sesion = EstadoSesion::Activa(Box::new(sesion));
            self.ultima_actividad = Instant::now();
            self.guardar_sesion();
        }
        self.turno = Some(turno);
        self.enviar_a_sesion(turno, contenido).await
    }

    /// Ejecuta la preparación pendiente del worktree recién creado, si la hay.
    ///
    /// Se consume antes de ejecutarse: si falla no se reintenta y el worktree
    /// queda creado. No retiene el lock del almacén.
    async fn ejecutar_preparacion(&mut self) -> Result<(), ErrorMotor> {
        let Some(pendiente) = self
            .modo_worktree
            .as_mut()
            .and_then(|m| m.preparacion_pendiente.take())
        else {
            return Ok(());
        };
        let resultado =
            preparar_worktree(&pendiente.raiz_checkout, &pendiente.raiz_worktree).await?;
        if let Some(modo) = self.modo_worktree.as_mut() {
            modo.preparacion = resultado;
        }
        Ok(())
    }

    /// Valida sin mutar que el mensaje pueda enviarse ahora.
    fn validar_envio(&self, contenido: &str) -> Result<(), ErrorMotor> {
        let hilo = self.hilo;
        let turno_local = self.turno.is_some();
        let sesion_ocupada = self.sesion_ref().is_some_and(|s| s.turno_activo());
        con_almacen(&self.almacen, |a| {
            if turno_local || a.estado().turno_activo(hilo).is_some() {
                return Err(ErrorDecision::TurnoActivoEnHilo(hilo).into());
            }
            if sesion_ocupada {
                return Err(ErrorMotor::EstadoInvalido(
                    "la sesión aún no terminó el turno anterior".to_owned(),
                ));
            }
            decidir(
                a.estado(),
                &Comando::EnviarMensajeUsuario {
                    id: MensajeId::nuevo(),
                    hilo,
                    contenido: contenido.to_owned(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        })
    }

    /// Resuelve una sola vez el directorio de trabajo del modo worktree.
    ///
    /// Crea o adopta el worktree canónico del hilo si el proyecto es un repo
    /// git y fija el `cwd` de la configuración del agente.
    fn resolver_directorio(&mut self) -> Result<(), ErrorMotor> {
        let Some(modo) = &self.modo_worktree else {
            return Ok(());
        };
        if modo.dir_trabajo.is_some() {
            return Ok(());
        }
        let hilo = self.hilo;
        let ruta_proyecto = con_almacen(&self.almacen, |a| {
            let h = a
                .estado()
                .hilo(hilo)
                .ok_or(ErrorDecision::HiloNoExiste(hilo))?;
            let p = a
                .estado()
                .proyecto(h.proyecto)
                .ok_or(ErrorDecision::ProyectoNoExiste(h.proyecto))?;
            Ok(PathBuf::from(&p.ruta))
        })?;
        let mut pendiente = None;
        let (worktree, dir_trabajo) = match &modo.worktree {
            Some(wt) => {
                let repo = Repo::abrir(&ruta_proyecto)?;
                let (_, rel) = subcarpeta_del_proyecto(&repo, &ruta_proyecto)?;
                verificar_worktree_persistido(&repo, wt)?;
                (Some(wt.clone()), Path::new(&wt.ruta).join(rel))
            }
            None => match Repo::abrir(&ruta_proyecto) {
                // Git respondió que no es un repo: el agente corre en la carpeta.
                // Cualquier otro fallo (repo corrupto, `safe.directory`, lock) se
                // devuelve para no perder el aislamiento sin avisar.
                Err(e) if no_es_repo(&e) => (None, ruta_proyecto),
                Err(e) => return Err(e.into()),
                Ok(repo) => {
                    let base = modo.directorio_base.clone();
                    let confianza = modo.proyecto_de_confianza;
                    let (wt, dir, raiz_checkout) =
                        self.crear_o_adoptar_worktree(&repo, &ruta_proyecto, &base)?;
                    // Solo un worktree creado aquí (no adoptado) se prepara.
                    if confianza && let Some(raiz_checkout) = raiz_checkout {
                        pendiente = Some(PreparacionPendiente {
                            raiz_checkout,
                            raiz_worktree: PathBuf::from(&wt.ruta),
                        });
                    }
                    (Some(wt), dir)
                }
            },
        };
        if let Some(config) = self.config_base.as_mut() {
            fijar_cwd(config, &dir_trabajo);
        }
        if let Some(modo) = self.modo_worktree.as_mut() {
            modo.worktree = worktree;
            modo.dir_trabajo = Some(dir_trabajo);
            modo.preparacion_pendiente = pendiente;
        }
        Ok(())
    }

    /// Crea (o adopta si git ya lo tiene) el worktree canónico del hilo y lo
    /// persiste. Devuelve el worktree, el directorio de trabajo del agente y,
    /// solo si este motor creó el worktree, la raíz del checkout del repo.
    fn crear_o_adoptar_worktree(
        &self,
        repo: &Repo,
        ruta_proyecto: &Path,
        base: &Path,
    ) -> Result<(WorktreeHilo, PathBuf, Option<PathBuf>), ErrorMotor> {
        let hilo = self.hilo;
        let (raiz, rel) = subcarpeta_del_proyecto(repo, ruta_proyecto)?;
        let base = preparar_directorio_base(base, &raiz)?;
        let ruta = base.join(hilo.to_string().to_lowercase());
        let rama = format!("aether/{hilo}").to_lowercase();
        let ruta_texto = ruta
            .to_str()
            .ok_or_else(|| {
                ErrorMotor::EstadoInvalido(format!(
                    "la ruta del worktree no es UTF-8 válido: {}",
                    ruta.display()
                ))
            })?
            .to_owned();

        let existente = repo
            .listar_worktrees()?
            .into_iter()
            .any(|w| misma_ruta(&w.ruta, &ruta) && w.rama.as_deref() == Some(rama.as_str()));
        if !existente {
            repo.crear_worktree(&rama, "HEAD", &ruta)?;
        }
        let asignado = con_almacen(&self.almacen, |a| {
            a.ejecutar(
                Comando::AsignarWorktree {
                    hilo,
                    ruta: ruta_texto.clone(),
                    rama: rama.clone(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        });
        if let Err(e) = asignado {
            // Otro motor del mismo hilo pudo persistir este mismo worktree: se
            // adopta en vez de borrarlo.
            if matches!(
                e,
                ErrorMotor::Decision(ErrorDecision::WorktreeYaAsignado(_))
            ) {
                let persistido = con_almacen(&self.almacen, |a| Ok(a.worktree_de_hilo(hilo)?))?;
                if let Some(wt) = persistido
                    && misma_ruta(Path::new(&wt.ruta), &ruta)
                    && wt.rama == rama
                {
                    return Ok((wt, ruta.join(rel), None));
                }
            }
            if existente {
                return Err(e);
            }
            return Err(e.con_limpieza(deshacer_worktree(repo, &ruta, &rama)));
        }
        let dir_trabajo = ruta.join(rel);
        Ok((
            WorktreeHilo {
                hilo,
                ruta: ruta_texto,
                rama,
            },
            dir_trabajo,
            (!existente).then_some(raiz),
        ))
    }

    /// Relanza la sesión pausada por inactividad reanudando la sesión previa.
    ///
    /// Valida el hilo y el contenido sin mutar el almacén antes de lanzar el
    /// subproceso; el lock del almacén nunca se retiene durante el arranque.
    async fn reanudar(&mut self, contenido: &str) -> Result<(), ErrorMotor> {
        self.validar_envio(contenido)?;
        let config = self.config_reanudar()?;
        let sesion = SesionAgente::iniciar(config).await?;
        self.sesion = EstadoSesion::Activa(Box::new(sesion));
        self.ultima_actividad = Instant::now();
        self.guardar_sesion();
        Ok(())
    }

    /// Configuración para relanzar la sesión pausada reanudando la previa.
    fn config_reanudar(&self) -> Result<ConfigAgente, ErrorMotor> {
        match &self.config_base {
            Some(ConfigAgente::Claude(base)) => {
                let mut c = base.clone();
                c.reanudar = self.ultimo_session_id.clone().or(c.reanudar);
                Ok(ConfigAgente::Claude(c))
            }
            Some(ConfigAgente::Acp(_)) => Err(ErrorMotor::EstadoInvalido(
                "el proveedor ACP no admite reanudar la sesión pausada por inactividad".to_owned(),
            )),
            None => Err(ErrorMotor::EstadoInvalido(
                "sin configuración para relanzar la sesión pausada por inactividad".to_owned(),
            )),
        }
    }

    /// Cierra el subproceso si lleva al menos `plazo` sin actividad y está en
    /// el límite de un turno (usa `PLAZO_INACTIVIDAD_DEFECTO` si es `None`).
    ///
    /// Se invoca bajo demanda: el motor no arranca temporizadores propios.
    pub async fn cerrar_si_inactivo(
        &mut self,
        plazo: Option<Duration>,
    ) -> Result<Option<Terminacion>, ErrorMotor> {
        self.cerrar_si_inactivo_en(Instant::now(), plazo.unwrap_or(PLAZO_INACTIVIDAD_DEFECTO))
            .await
    }

    /// Igual que `cerrar_si_inactivo`, tomando `ahora` como instante actual.
    ///
    /// Devuelve `Ok(None)` sin tocar el subproceso si ya está pausado, si hay
    /// un turno, aprobaciones (también en espera), seguimientos, texto sin
    /// volcar o eventos pendientes, o si no
    /// venció el plazo. Rechaza plazos menores que `PLAZO_INACTIVIDAD_MINIMO`.
    pub async fn cerrar_si_inactivo_en(
        &mut self,
        ahora: Instant,
        plazo: Duration,
    ) -> Result<Option<Terminacion>, ErrorMotor> {
        if plazo < PLAZO_INACTIVIDAD_MINIMO {
            return Err(ErrorMotor::EstadoInvalido(format!(
                "el plazo de inactividad debe ser de al menos {} s",
                PLAZO_INACTIVIDAD_MINIMO.as_secs()
            )));
        }
        let ocupada = match &self.sesion {
            EstadoSesion::Activa(s) => {
                s.turno_activo()
                    || s.aprobaciones_pendientes() > 0
                    || s.pendientes_seguimiento() > 0
            }
            EstadoSesion::PausadaPorInactividad | EstadoSesion::SinIniciar => return Ok(None),
        };
        if ocupada
            || self.turno.is_some()
            || self.aprobaciones_pendientes() > 0
            || !self.bufer_texto.is_empty()
            || !self.salida.is_empty()
            || ahora.saturating_duration_since(self.ultima_actividad) < plazo
        {
            return Ok(None);
        }
        let id = self.session_id().map(str::to_owned);
        self.ultimo_session_id = id;
        let estado = std::mem::replace(&mut self.sesion, EstadoSesion::PausadaPorInactividad);
        let EstadoSesion::Activa(mut sesion) = estado else {
            return Ok(None);
        };
        // Cierre amable por EOF y, si no responde, terminación del árbol. Al
        // soltar la sesión el árbol muere aunque la cancelación falle.
        let terminacion = sesion.cancelar().await;
        drop(sesion);
        Ok(Some(terminacion?))
    }

    /// Lee el siguiente evento de la sesión, lo aplica en el almacén y lo entrega al llamador.
    pub async fn siguiente_evento(&mut self) -> Result<Option<EventoMotor>, ErrorMotor> {
        loop {
            self.esperar_salida().await;
            match self.procesar_salida().await? {
                Avance::Evento(ev) => return Ok(Some(ev)),
                Avance::Fin => return Ok(None),
                Avance::SinEvento => {}
            }
        }
    }

    /// Espera hasta que haya salida del agente lista para
    /// [`Self::procesar_salida`]: un evento retenido, una línea leída o el fin
    /// del stdout. No consume nada y se puede cancelar sin pérdida.
    pub async fn esperar_salida(&mut self) {
        if !self.salida.is_empty() {
            return;
        }
        if let EstadoSesion::Activa(sesion) = &mut self.sesion {
            sesion.esperar_evento().await;
        }
    }

    /// Procesa como mucho una unidad de salida ya disponible y la aplica en el
    /// almacén. Puede esperar escrituras al agente, pero no salida nueva si
    /// antes se esperó con [`Self::esperar_salida`].
    pub async fn procesar_salida(&mut self) -> Result<Avance, ErrorMotor> {
        if let Some(ev) = self.salida.pop_front() {
            return Ok(Avance::Evento(ev));
        }
        let EstadoSesion::Activa(sesion) = &mut self.sesion else {
            return Ok(Avance::Fin);
        };
        match sesion.paso().await {
            Ok(PasoAgente::Evento(ev)) => {
                self.ultima_actividad = Instant::now();
                self.guardar_sesion();
                self.procesar(ev).await.map(Avance::Evento)
            }
            Ok(PasoAgente::SinEvento) => {
                self.ultima_actividad = Instant::now();
                self.guardar_sesion();
                Ok(Avance::SinEvento)
            }
            Ok(PasoAgente::Fin) => match self.turno {
                Some(turno) => {
                    self.cerrar_turno(Cierre::Fallo)?;
                    Ok(Avance::Evento(EventoMotor::TurnoAbortadoPorCaida { turno }))
                }
                None => Ok(Avance::Fin),
            },
            Err(e) => {
                if self.turno.is_some() {
                    self.cerrar_turno(Cierre::Fallo)?;
                }
                Err(ErrorMotor::Agente(e))
            }
        }
    }

    /// Aplica un evento del agente al almacén y devuelve el evento a entregar.
    async fn procesar(&mut self, evento: EventoAgente) -> Result<EventoMotor, ErrorMotor> {
        // La cuota es del proveedor, no del turno: se registra haya turno o no.
        if let EventoAgente::Cuota(lectura) = evento {
            return self.registrar_cuota(&lectura);
        }
        let Some(turno) = self.turno else {
            return Ok(EventoMotor::Agente(evento));
        };
        match evento {
            EventoAgente::TextoParcial { ref texto } => {
                self.bufer_texto.push_str(texto);
                if self.bufer_texto.len() > MAX_BYTES_BUFER_TEXTO {
                    self.volcar_bufer_excedido(turno).await?;
                }
            }
            EventoAgente::MensajeCompleto { ref texto } => {
                let mut nuevo = texto.clone();
                let res = con_almacen(&self.almacen, |a| {
                    volcar_texto(a, turno, &mut self.bufer_texto)?;
                    if self.bufer_texto.is_empty() {
                        volcar_texto(a, turno, &mut nuevo)?;
                    }
                    Ok(())
                });
                // Lo que no pudo persistirse (turno sin correr o fallo del
                // almacén) se conserva en el búfer.
                self.bufer_texto.push_str(&nuevo);
                res?;
            }
            EventoAgente::SolicitudAprobacion {
                id,
                herramienta,
                descripcion,
                opciones,
            } => {
                let solicitud = SolicitudEnEspera {
                    id,
                    herramienta,
                    descripcion,
                    opciones,
                };
                if !self.a_agente.is_empty() {
                    if self.aprobaciones_en_espera.len() >= self.max_en_espera {
                        return Ok(self.rechazar_por_exceso(solicitud).await);
                    }
                    let reenviado = EventoAgente::SolicitudAprobacion {
                        id: solicitud.id.clone(),
                        herramienta: solicitud.herramienta.clone(),
                        descripcion: solicitud.descripcion.clone(),
                        opciones: solicitud.opciones,
                    };
                    self.aprobaciones_en_espera.push_back(solicitud);
                    return Ok(EventoMotor::Agente(reenviado));
                }
                return self.registrar_aprobacion(turno, solicitud);
            }
            EventoAgente::FinTurno {
                ref razon,
                ref mensaje_error,
            } => {
                let cierre = match razon {
                    RazonFinTurno::Completado => Cierre::Exito,
                    RazonFinTurno::Cancelado => Cierre::Cancelado,
                    _ => Cierre::Fallo,
                };
                let estado = self.cerrar_turno(cierre)?;
                return Ok(EventoMotor::TurnoFinalizado {
                    turno,
                    estado,
                    razon: razon.clone(),
                    mensaje_error: mensaje_error.clone(),
                });
            }
            _ => {}
        }
        Ok(EventoMotor::Agente(evento))
    }

    /// Registra la lectura de cuota y encola el aviso si el almacén lo decidió.
    fn registrar_cuota(&mut self, lectura: &LecturaCuota) -> Result<EventoMotor, ErrorMotor> {
        let ahora = Instante::ahora();
        let comando = Comando::ActualizarCuota {
            proveedor: self.proveedor.clone(),
            usado_pct: lectura.usado_pct,
            ventana: lectura.ventana.clone(),
            reinicio: reinicio_de(lectura, ahora),
            agotada: lectura.agotada,
            costo_usd: lectura.costo_usd,
        };
        let confirmados = con_almacen(&self.almacen, |a| Ok(a.ejecutar(comando, ahora)?))?;
        let mut actualizada = None;
        for confirmado in confirmados {
            match confirmado.evento {
                Evento::CuotaActualizada { cuota } => actualizada = Some(cuota),
                Evento::AvisoCuota { cuota, umbral_pct } => {
                    self.salida
                        .push_back(EventoMotor::AvisoCuota { cuota, umbral_pct });
                }
                _ => {}
            }
        }
        let cuota = actualizada.ok_or_else(|| {
            ErrorMotor::EstadoInvalido("la lectura de cuota no quedó registrada".to_owned())
        })?;
        Ok(EventoMotor::CuotaActualizada { cuota })
    }

    /// Persiste el texto acumulado que superó `MAX_BYTES_BUFER_TEXTO`.
    ///
    /// Si el turno no admite texto ahora (espera una aprobación), falla cerrado:
    /// interrumpe la sesión (best effort), cierra el turno como fallido y
    /// devuelve un error.
    async fn volcar_bufer_excedido(&mut self, turno: TurnoId) -> Result<(), ErrorMotor> {
        con_almacen(&self.almacen, |a| {
            volcar_texto(a, turno, &mut self.bufer_texto)
        })?;
        if self.bufer_texto.len() <= MAX_BYTES_BUFER_TEXTO {
            return Ok(());
        }
        let bytes = self.bufer_texto.len();
        if let EstadoSesion::Activa(sesion) = &mut self.sesion {
            let _ = sesion.interrumpir_turno().await;
        }
        self.cerrar_turno(Cierre::Fallo)?;
        Err(ErrorMotor::EstadoInvalido(format!(
            "el texto del asistente sin persistir excede el máximo ({bytes} bytes; máximo {MAX_BYTES_BUFER_TEXTO})"
        )))
    }

    /// Deniega (best effort) una solicitud que no cabe en espera y la informa
    /// como rechazada, sin registrarla.
    async fn rechazar_por_exceso(&mut self, solicitud: SolicitudEnEspera) -> EventoMotor {
        let motivo = format!(
            "demasiadas aprobaciones en espera (máximo {})",
            self.max_en_espera
        );
        if let EstadoSesion::Activa(sesion) = &mut self.sesion {
            let _ = sesion
                .responder_aprobacion(
                    &solicitud.id,
                    DecisionAgente::Denegar {
                        mensaje: Some(motivo.clone()),
                    },
                )
                .await;
        }
        EventoMotor::Agente(EventoAgente::AprobacionRechazada {
            herramienta: solicitud.herramienta,
            descripcion: solicitud.descripcion,
            motivo,
        })
    }

    /// Registra `PedirAprobacion` y guarda el mapeo entre ambos identificadores.
    fn registrar_aprobacion(
        &mut self,
        turno: TurnoId,
        solicitud: SolicitudEnEspera,
    ) -> Result<EventoMotor, ErrorMotor> {
        let descripcion = if !solicitud.descripcion.trim().is_empty() {
            solicitud.descripcion.clone()
        } else if !solicitud.herramienta.trim().is_empty() {
            solicitud.herramienta.clone()
        } else {
            "solicitud de aprobación".to_owned()
        };
        let aprobacion = AprobacionId::nuevo();
        con_almacen(&self.almacen, |a| {
            volcar_texto(a, turno, &mut self.bufer_texto)?;
            a.ejecutar(
                Comando::PedirAprobacion {
                    id: aprobacion,
                    turno,
                    descripcion: descripcion.clone(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        self.a_agente.insert(aprobacion, solicitud.id.clone());
        self.a_dominio.insert(solicitud.id, aprobacion);
        Ok(EventoMotor::AprobacionSolicitada {
            aprobacion,
            turno,
            herramienta: solicitud.herramienta,
            descripcion,
            opciones: solicitud.opciones,
        })
    }

    /// Responde a una solicitud de aprobación pendiente y la resuelve en el almacén.
    pub async fn resolver_aprobacion(
        &mut self,
        aprobacion: AprobacionId,
        decision: DecisionAgente,
    ) -> Result<(), ErrorMotor> {
        let Some(id_agente) = self.a_agente.get(&aprobacion).cloned() else {
            let hilo = self.hilo;
            return con_almacen(&self.almacen, |a| {
                // En memoria solo quedan las pendientes; las decididas se buscan en SQLite.
                let estado = match a.estado().aprobacion(aprobacion) {
                    Some(x) => Some(x.estado),
                    None => estado_aprobacion_persistida(a, hilo, aprobacion)?,
                };
                match estado {
                    None => Err(ErrorDecision::AprobacionNoExiste(aprobacion).into()),
                    Some(EstadoAprobacion::Pendiente) => Err(ErrorMotor::EstadoInvalido(format!(
                        "la aprobación {aprobacion} no está gestionada por este motor"
                    ))),
                    Some(_) => Err(ErrorDecision::AprobacionYaResuelta(aprobacion).into()),
                }
            });
        };
        let aprobada = match &decision {
            DecisionAgente::Permitir | DecisionAgente::PermitirSiempre => true,
            DecisionAgente::Denegar { .. } => false,
        };
        // Si la sesión rechaza la opción, la solicitud queda intacta para reintentar.
        self.sesion_mut()?
            .responder_aprobacion(&id_agente, decision)
            .await?;
        self.ultima_actividad = Instant::now();

        con_almacen(&self.almacen, |a| {
            a.ejecutar(
                Comando::ResolverAprobacion {
                    id: aprobacion,
                    aprobada,
                },
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        self.a_agente.remove(&aprobacion);
        self.a_dominio.remove(&id_agente);

        if let (Some(turno), Some(siguiente)) =
            (self.turno, self.aprobaciones_en_espera.pop_front())
        {
            let ev = self.registrar_aprobacion(turno, siguiente)?;
            self.salida.push_back(ev);
        }
        Ok(())
    }

    /// Interrumpe el turno activo en la sesión y cancela el turno en el almacén.
    pub async fn interrumpir_turno(&mut self) -> Result<(), ErrorMotor> {
        if self.turno.is_none() {
            return Err(ErrorMotor::EstadoInvalido(
                "no hay un turno activo que interrumpir".to_owned(),
            ));
        }
        self.sesion_mut()?.interrumpir_turno().await?;
        self.ultima_actividad = Instant::now();
        self.cerrar_turno(Cierre::Cancelado)?;
        Ok(())
    }

    /// Cancela forzosamente la sesión y cualquier turno activo en el almacén.
    pub async fn cancelar(&mut self) -> Result<Terminacion, ErrorMotor> {
        let terminacion = self.sesion_mut()?.cancelar().await;
        let cierre = self.cerrar_si_activo();
        let terminacion = terminacion?;
        cierre?;
        Ok(terminacion)
    }

    /// Cierra ordenadamente la sesión asegurando que no queden turnos colgados.
    pub async fn cerrar(&mut self) -> Result<Terminacion, ErrorMotor> {
        let terminacion = self.sesion_mut()?.cerrar().await;
        let cierre = self.cerrar_si_activo();
        let terminacion = terminacion?;
        cierre?;
        Ok(terminacion)
    }

    fn cerrar_si_activo(&mut self) -> Result<(), ErrorMotor> {
        if self.turno.is_some() {
            self.cerrar_turno(Cierre::Cancelado)?;
        }
        Ok(())
    }

    /// Cierra el turno activo en el almacén.
    ///
    /// El estado local solo se limpia cuando el cierre queda confirmado; si el
    /// almacén falla, el turno sigue activo y, si el fallo es transitorio, la
    /// operación puede reintentarse. Un mutex envenenado no se recupera.
    fn cerrar_turno(&mut self, cierre: Cierre) -> Result<EstadoTurno, ErrorMotor> {
        let Some(turno) = self.turno else {
            return Err(ErrorMotor::EstadoInvalido(
                "no hay un turno activo".to_owned(),
            ));
        };
        let aprobaciones: Vec<AprobacionId> = self.a_agente.keys().copied().collect();
        let hilo = self.hilo;

        let estado = con_almacen(&self.almacen, |a| {
            let ahora = Instante::ahora();
            // Con aprobaciones pendientes el turno no admite texto ni cierre exitoso.
            for id in aprobaciones {
                let pendiente = a.estado().aprobacion(id).map(|x| x.estado)
                    == Some(EstadoAprobacion::Pendiente);
                if pendiente {
                    a.ejecutar(
                        Comando::ResolverAprobacion {
                            id,
                            aprobada: false,
                        },
                        ahora,
                    )?;
                }
            }
            volcar_texto(a, turno, &mut self.bufer_texto)?;
            let comando = match cierre {
                Cierre::Exito => Comando::TerminarTurno { turno, exito: true },
                Cierre::Fallo => Comando::TerminarTurno {
                    turno,
                    exito: false,
                },
                Cierre::Cancelado => Comando::CancelarTurno { turno },
            };
            a.ejecutar(comando, ahora)?;
            // Un turno cerrado ya no vive en memoria: el estado final se lee de SQLite.
            a.turnos_de_hilo(hilo)?
                .into_iter()
                .find(|t| t.id == turno)
                .map(|t| t.estado)
                .ok_or_else(|| ErrorMotor::EstadoInvalido(format!("el turno {turno} no existe")))
        })?;

        self.turno = None;
        self.bufer_texto.clear();
        self.a_agente.clear();
        self.a_dominio.clear();
        self.aprobaciones_en_espera.clear();
        self.salida
            .retain(|ev| !matches!(ev, EventoMotor::AprobacionSolicitada { .. }));
        self.guardar_sesion();
        Ok(estado)
    }

    /// Identificador del hilo gestionado por este motor.
    pub fn hilo_id(&self) -> HiloId {
        self.hilo
    }

    /// Identificador del turno activo gestionado por el motor, si existe.
    pub fn turno_activo(&self) -> Option<TurnoId> {
        self.turno
    }

    /// Identificador de sesión reportado por el proveedor, si ya está disponible.
    ///
    /// Con la sesión pausada por inactividad devuelve el último conocido.
    pub fn session_id(&self) -> Option<&str> {
        let actual = self.sesion_ref().and_then(|s| s.session_id());
        actual.or(self.ultimo_session_id.as_deref())
    }

    /// Instante de la última actividad registrada en el motor.
    pub fn ultima_actividad(&self) -> Instant {
        self.ultima_actividad
    }

    /// Worktree del hilo en modo worktree (persistido o recién creado); `None`
    /// en modo normal, antes del primer mensaje de un hilo sin worktree o si el
    /// proyecto no es un repo git.
    pub fn worktree(&self) -> Option<&WorktreeHilo> {
        self.modo_worktree.as_ref()?.worktree.as_ref()
    }

    /// Resultado de la preparación del worktree ejecutada con éxito por este
    /// motor; `None` si no se ejecutó (proyecto sin confianza, sin archivo de
    /// preparación, worktree reutilizado o adoptado, proyecto sin git o modo
    /// normal).
    pub fn preparacion(&self) -> Option<&ResultadoPreparacion> {
        self.modo_worktree.as_ref()?.preparacion.as_ref()
    }

    /// Indica si el subproceso del agente está en marcha (no pausado por
    /// inactividad ni pendiente de iniciar).
    pub fn sesion_activa(&self) -> bool {
        matches!(self.sesion, EstadoSesion::Activa(_))
    }

    /// Memoria actual del subproceso del agente; `None` si está cerrado,
    /// pausado por inactividad o la plataforma no permite medirla.
    pub fn memoria(&self) -> Option<MemoriaProceso> {
        self.sesion_ref().and_then(|s| s.memoria())
    }

    fn sesion_ref(&self) -> Option<&SesionAgente> {
        match &self.sesion {
            EstadoSesion::Activa(s) => Some(s),
            EstadoSesion::PausadaPorInactividad | EstadoSesion::SinIniciar => None,
        }
    }

    fn sesion_mut(&mut self) -> Result<&mut SesionAgente, ErrorMotor> {
        match &mut self.sesion {
            EstadoSesion::Activa(s) => Ok(s),
            otro => Err(error_sin_subproceso(otro)),
        }
    }

    /// Cantidad de aprobaciones pendientes conocidas por el motor.
    pub fn aprobaciones_pendientes(&self) -> usize {
        self.a_agente.len() + self.aprobaciones_en_espera.len()
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn relativa_a_devuelve_el_resto_o_none() {
        let raiz = Path::new("/a/b");
        assert_eq!(
            relativa_a(Path::new("/a/b/c/d"), raiz),
            Some(PathBuf::from("c/d"))
        );
        assert_eq!(relativa_a(Path::new("/a/b"), raiz), Some(PathBuf::new()));
        assert_eq!(relativa_a(Path::new("/a/bc"), raiz), None);
        assert_eq!(relativa_a(Path::new("/a"), raiz), None);
        assert!(misma_ruta(Path::new("/a/b/"), raiz));
        assert!(!misma_ruta(Path::new("/a/b/c"), raiz));
    }

    #[test]
    fn normalizar_lexica_resuelve_punto_y_punto_punto() {
        let raiz = std::env::temp_dir();
        let ruta = raiz.join("x").join("..").join(".").join("wt");
        assert_eq!(normalizar_lexica(&ruta).unwrap(), raiz.join("wt"));
        let raiz_fs: PathBuf = raiz.ancestors().last().unwrap().to_path_buf();
        assert!(normalizar_lexica(&raiz_fs.join("..")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn rutas_de_windows_se_normalizan() {
        assert_eq!(
            sin_prefijo_verbatim(Path::new(r"\\?\C:\Uno\Dos")).unwrap(),
            PathBuf::from(r"C:\Uno\Dos")
        );
        assert_eq!(
            sin_prefijo_verbatim(Path::new(r"C:\Uno")).unwrap(),
            PathBuf::from(r"C:\Uno")
        );
        assert!(sin_prefijo_verbatim(Path::new(r"\\?\UNC\srv\rec\x")).is_err());
        assert!(sin_prefijo_verbatim(Path::new(r"\\srv\rec\x")).is_err());
        assert!(misma_ruta(
            Path::new("c:/uno/DOS"),
            Path::new(r"C:\Uno\Dos")
        ));
        assert_eq!(
            relativa_a(Path::new(r"C:\UNO\dos\Tres"), Path::new("c:/uno/Dos")),
            Some(PathBuf::from("Tres"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn rutas_unix_distinguen_mayusculas() {
        assert!(!misma_ruta(Path::new("/A/b"), Path::new("/a/b")));
        assert_eq!(
            sin_prefijo_verbatim(Path::new("/a/b")).unwrap(),
            PathBuf::from("/a/b")
        );
    }
}
