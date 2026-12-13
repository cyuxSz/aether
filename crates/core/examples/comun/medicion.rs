//! Utilidades compartidas por los ejemplos que miden la apertura de un hilo
//! largo: crea el hilo sintetico, mide tiempo y memoria del proceso y lanza
//! cada medicion en un proceso hijo para que no se contaminen entre si.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aether_core::almacen::Almacen;
use aether_core::dominio::{Instante, Mensaje, Rol};
use aether_core::ids::{HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, Evento};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Mensajes del hilo sintetico.
pub const MENSAJES: usize = 5_000;
const LOTE: usize = 500;
const T0: Instante = Instante(1_700_000_000_000);

/// Resultado de una medicion, impreso por el hijo en una sola linea.
pub struct Medicion {
    pub api: String,
    pub mensajes: usize,
    pub bytes_leidos: u64,
    pub ms: f64,
    pub rss_antes: u64,
    pub rss_despues: u64,
    pub pico: u64,
}

impl Medicion {
    pub fn a_linea(&self) -> String {
        format!(
            "MEDICION\t{}\t{}\t{}\t{:.2}\t{}\t{}\t{}",
            self.api,
            self.mensajes,
            self.bytes_leidos,
            self.ms,
            self.rss_antes,
            self.rss_despues,
            self.pico
        )
    }

    pub fn desde_linea(linea: &str) -> Option<Self> {
        let c: Vec<&str> = linea.strip_prefix("MEDICION\t")?.split('\t').collect();
        Some(Self {
            api: c.first()?.to_string(),
            mensajes: c.get(1)?.parse().ok()?,
            bytes_leidos: c.get(2)?.parse().ok()?,
            ms: c.get(3)?.parse().ok()?,
            rss_antes: c.get(4)?.parse().ok()?,
            rss_despues: c.get(5)?.parse().ok()?,
            pico: c.get(6)?.parse().ok()?,
        })
    }
}

/// Memoria residente del proceso actual (working set en Windows), en bytes.
pub fn rss() -> u64 {
    let pid = sysinfo::get_current_pid().expect("pid propio");
    rss_de(&mut System::new(), pid)
}

fn rss_de(sistema: &mut System, pid: Pid) -> u64 {
    sistema.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        ProcessRefreshKind::new().with_memory(),
    );
    sistema.process(pid).map(|p| p.memory()).unwrap_or(0)
}

/// Ejecuta `f` midiendo tiempo, residente antes/despues y pico (muestreo cada 1 ms).
/// El resultado de `f` se mantiene vivo al medir `rss_despues`, como lo
/// retendria la vista del hilo.
pub fn medir<T>(
    api: &str,
    f: impl FnOnce() -> T,
    resumen: impl Fn(&T) -> (usize, u64),
) -> Medicion {
    let pid = sysinfo::get_current_pid().expect("pid propio");
    let rss_antes = rss();
    let pico = Arc::new(AtomicU64::new(rss_antes));
    let parar = Arc::new(AtomicBool::new(false));
    let muestreo = {
        let pico = Arc::clone(&pico);
        let parar = Arc::clone(&parar);
        thread::spawn(move || {
            let mut sistema = System::new();
            while !parar.load(Ordering::Relaxed) {
                pico.fetch_max(rss_de(&mut sistema, pid), Ordering::Relaxed);
                thread::sleep(Duration::from_millis(1));
            }
        })
    };
    let inicio = Instant::now();
    let resultado = f();
    let ms = inicio.elapsed().as_secs_f64() * 1000.0;
    parar.store(true, Ordering::Relaxed);
    muestreo.join().expect("hilo de muestreo");
    let rss_despues = rss();
    pico.fetch_max(rss_despues, Ordering::Relaxed);
    let (mensajes, bytes_leidos) = resumen(&resultado);
    drop(resultado);
    Medicion {
        api: api.to_owned(),
        mensajes,
        bytes_leidos,
        ms,
        rss_antes,
        rss_despues,
        pico: pico.load(Ordering::Relaxed),
    }
}

/// Salida de herramienta realista (compilacion, tests, listados) de tamano variable.
fn salida_herramienta(i: usize) -> String {
    let lineas = 40 + (i * 37) % 400;
    let mut s = String::with_capacity(lineas * 80);
    for l in 0..lineas {
        match l % 4 {
            0 => s.push_str(&format!(
                "   Compiling crate-{l} v0.{i}.0 (C:/proyectos/aether/crates/modulo_{l})\n"
            )),
            1 => s.push_str(&format!("test almacen::tests::caso_{l}_{i} ... ok\n")),
            2 => s.push_str(&format!(
                "warning: unused variable `valor_{l}` --> src/archivo_{i}.rs:{l}:9\n"
            )),
            _ => s.push_str(&format!(
                "-rw-r--r-- 1 usuario 197121 {:>8} dic 13 16:{:02} archivo_{l}.rs\n",
                l * 131 + i,
                l % 60
            )),
        }
    }
    s
}

fn contenido(i: usize) -> (Rol, String) {
    match i % 3 {
        0 => (
            Rol::Usuario,
            format!("Revisa el modulo {i} y corre los tests, por favor."),
        ),
        1 => (
            Rol::Asistente,
            format!(
                "## Paso {i}\n\n{}",
                "Reviso el codigo y ejecuto la herramienta. ".repeat(30)
            ),
        ),
        _ => (Rol::Herramienta, salida_herramienta(i)),
    }
}

/// Crea en `ruta` un hilo con `MENSAJES` mensajes y devuelve su id.
pub fn crear_hilo_sintetico(ruta: &Path) -> HiloId {
    let mut almacen = Almacen::abrir(ruta).expect("abrir bd");
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar_varios(
            &[
                Comando::CrearProyecto {
                    id: proyecto,
                    nombre: "medicion".into(),
                    ruta: "C:/proyectos/medicion".into(),
                },
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo: "Hilo largo".into(),
                    proveedor: "claude".into(),
                },
                Comando::IniciarTurno { id: turno, hilo },
            ],
            T0,
        )
        .expect("crear hilo");
    for inicio in (0..MENSAJES).step_by(LOTE) {
        let eventos = (inicio..(inicio + LOTE).min(MENSAJES))
            .map(|i| {
                let (rol, contenido) = contenido(i);
                Evento::MensajeAgregado {
                    mensaje: Mensaje {
                        id: MensajeId::nuevo(),
                        hilo,
                        turno: Some(turno),
                        rol,
                        contenido,
                        creado: T0,
                    },
                }
            })
            .collect();
        almacen.commit(eventos, T0).expect("agregar mensajes");
    }
    hilo
}

/// Primer hilo del primer proyecto que tenga alguno (con `--bd` puede haber
/// proyectos sin hilos).
pub fn hilo_de(almacen: &Almacen) -> HiloId {
    almacen
        .listar_proyectos()
        .expect("proyectos")
        .iter()
        .find_map(|p| {
            almacen
                .hilos_de_proyecto(p.id)
                .expect("hilos")
                .first()
                .map(|h| h.id)
        })
        .expect("la BD no tiene ningun hilo")
}

/// Medicion de la API vieja: todos los mensajes con su contenido completo.
pub fn medir_vieja(ruta: &Path) -> Medicion {
    let almacen = Almacen::abrir(ruta).expect("abrir bd");
    let hilo = hilo_de(&almacen);
    medir(
        "mensajes_de_hilo",
        || almacen.mensajes_de_hilo(hilo).expect("mensajes"),
        |m| (m.len(), m.iter().map(|x| x.contenido.len() as u64).sum()),
    )
}

/// Directorio temporal con la BD sintetica; se borra al soltarse.
pub struct BdSintetica {
    pub ruta: PathBuf,
    propia: bool,
}

impl BdSintetica {
    /// Usa `ruta` si se da (sin borrarla) o crea una nueva en el temporal.
    ///
    /// Al pasar una BD existente con `--bd <ruta>`, `Almacen::abrir` la migra
    /// a v5 sin pedir confirmacion: no pasar la BD real, usar una copia.
    pub fn preparar(ruta: Option<PathBuf>) -> Self {
        if let Some(ruta) = ruta {
            if !ruta.exists() {
                crear_hilo_sintetico(&ruta);
            }
            return Self {
                ruta,
                propia: false,
            };
        }
        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-hilo-largo-{}-{}-{nanos}",
            std::process::id(),
            CONTADOR.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&dir).expect("directorio temporal nuevo");
        let ruta = dir.join("bd.db");
        crear_hilo_sintetico(&ruta);
        Self { ruta, propia: true }
    }
}

impl Drop for BdSintetica {
    fn drop(&mut self) {
        if self.propia
            && let Some(dir) = self.ruta.parent()
        {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Lanza este mismo ejecutable con `--medir <modo> <bd>` y lee su medicion.
pub fn medir_en_hijo(modo: &str, ruta: &Path) -> Medicion {
    let exe = std::env::current_exe().expect("ejecutable actual");
    let salida = Command::new(exe)
        .arg("--medir")
        .arg(modo)
        .arg(ruta)
        .output()
        .expect("lanzar medicion");
    assert!(salida.status.success(), "fallo la medicion {modo}");
    String::from_utf8_lossy(&salida.stdout)
        .lines()
        .find_map(Medicion::desde_linea)
        .expect("linea de medicion")
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Imprime la tabla de resultados.
pub fn imprimir_tabla(ruta: &Path, mediciones: &[Medicion]) {
    let tam = std::fs::metadata(ruta).map(|m| m.len()).unwrap_or(0);
    // El total sale de la API vieja (lee el hilo entero), no de la constante:
    // con `--bd` el hilo puede tener otro tamano.
    let total = mediciones
        .iter()
        .find(|m| m.api == "mensajes_de_hilo")
        .map(|m| m.mensajes.to_string())
        .unwrap_or_else(|| "?".into());
    println!("Hilo: {total} mensajes, BD {:.1} MiB", mib(tam));
    println!(
        "| API | mensajes | MiB leidos | ms | RSS antes MiB | RSS despues MiB | retenido MiB | pico sobre base MiB |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    for m in mediciones {
        println!(
            "| {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |",
            m.api,
            m.mensajes,
            mib(m.bytes_leidos),
            m.ms,
            mib(m.rss_antes),
            mib(m.rss_despues),
            mib(m.rss_despues.saturating_sub(m.rss_antes)),
            mib(m.pico.saturating_sub(m.rss_antes)),
        );
    }
}

/// Argumentos comunes: `--medir <modo> <bd>` (hijo) o `[--bd <ruta>]` (padre).
///
/// Aviso: `--bd <ruta>` abre la BD con `Almacen::abrir`, que la migra a v5 si
/// estaba en una version anterior; no pasar la BD real, usar siempre una copia.
pub enum Args {
    Hijo { modo: String, ruta: PathBuf },
    Padre { bd: Option<PathBuf> },
}

pub fn leer_args() -> Args {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--medir") => Args::Hijo {
            modo: args.get(1).expect("modo").clone(),
            ruta: PathBuf::from(args.get(2).expect("ruta de la bd")),
        },
        Some("--bd") => Args::Padre {
            bd: Some(PathBuf::from(args.get(1).expect("ruta de la bd"))),
        },
        _ => Args::Padre { bd: None },
    }
}
