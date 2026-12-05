//! Ciclo de vida de las sesiones del puente: una sola por hilo, sin perder
//! ordenes y sin cortar el procesamiento de la salida del agente a medias.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aether_app::modelo_hilo::{EstadoVistaTurno, ModeloHilo};
use aether_app::puente_motor::{
    FabricaMotor, MotorConversacion, NotificacionHilo, OrdenHilo, PuenteMotor,
};
use aether_core::almacen::Almacen;
use aether_core::dominio::Instante;
use aether_core::ids::{AprobacionId, HiloId, ProyectoId};
use aether_core::orquestador::Comando;
use aether_motor::{Avance, ErrorMotor, EventoMotor};
use aether_proveedores::agente::{ConfigAgente, DecisionAgente, EventoAgente};
use tokio::sync::{Semaphore, mpsc};

const T0: Instante = Instante(1_700_000_000_000);

fn almacen_con_hilo() -> (Arc<Mutex<Almacen>>, HiloId) {
    let mut almacen = Almacen::en_memoria().expect("almacen");
    let proyecto = ProyectoId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: proyecto,
                nombre: "demo".into(),
                ruta: "proyectos/demo".into(),
            },
            T0,
        )
        .expect("proyecto");
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "Hilo".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .expect("hilo");
    (Arc::new(Mutex::new(almacen)), hilo)
}

fn parcial(texto: &str) -> EventoMotor {
    EventoMotor::Agente(EventoAgente::TextoParcial {
        texto: texto.into(),
    })
}

#[derive(Default)]
struct Registro {
    mensajes: Vec<String>,
    interrupciones: usize,
    /// Veces que se empezo a procesar una salida ya lista.
    procesando: usize,
    /// Veces que ese procesamiento llego hasta el final.
    procesados: usize,
    cierres_iniciados: usize,
    cierres: usize,
}

/// Puertas que el test abre para simular escrituras lentas al agente.
struct Puertas {
    proceso: Arc<Semaphore>,
    cierre: Arc<Semaphore>,
}

/// Permisos de sobra para dejar una puerta abierta.
const MUCHOS: usize = 1 << 20;

struct MotorGuion {
    eventos: mpsc::UnboundedReceiver<EventoMotor>,
    /// Salida ya leida y pendiente de procesar; `Some(None)` es el fin.
    lista: Option<Option<EventoMotor>>,
    registro: Arc<Mutex<Registro>>,
    proceso: Arc<Semaphore>,
    cierre: Arc<Semaphore>,
    activo: bool,
}

impl MotorConversacion for MotorGuion {
    fn enviar_mensaje(
        &mut self,
        contenido: String,
    ) -> impl Future<Output = Result<(), ErrorMotor>> {
        self.registro.lock().unwrap().mensajes.push(contenido);
        self.activo = true;
        async { Ok(()) }
    }

    async fn esperar_salida(&mut self) {
        if self.lista.is_none() {
            // `recv` se puede cancelar sin perder nada; la asignacion ocurre
            // solo cuando ya hay algo.
            self.lista = Some(self.eventos.recv().await);
        }
    }

    async fn procesar_salida(&mut self) -> Result<Avance, ErrorMotor> {
        let Some(lista) = self.lista.take() else {
            return Ok(Avance::SinEvento);
        };
        self.registro.lock().unwrap().procesando += 1;
        // Simula una escritura al agente a mitad del procesamiento.
        self.proceso.acquire().await.expect("puerta").forget();
        self.registro.lock().unwrap().procesados += 1;
        Ok(match lista {
            Some(evento) => Avance::Evento(evento),
            None => Avance::Fin,
        })
    }

    fn resolver_aprobacion(
        &mut self,
        _aprobacion: AprobacionId,
        _decision: DecisionAgente,
    ) -> impl Future<Output = Result<(), ErrorMotor>> {
        async { Ok(()) }
    }

    fn interrumpir_turno(&mut self) -> impl Future<Output = Result<(), ErrorMotor>> {
        self.registro.lock().unwrap().interrupciones += 1;
        self.activo = false;
        async { Ok(()) }
    }

    fn turno_activo(&self) -> bool {
        self.activo
    }

    async fn cerrar(&mut self) {
        self.registro.lock().unwrap().cierres_iniciados += 1;
        self.cierre.acquire().await.expect("puerta").forget();
        self.registro.lock().unwrap().cierres += 1;
    }
}

struct FabricaGuion {
    inicios: Arc<AtomicUsize>,
    registro: Arc<Mutex<Registro>>,
    eventos: Mutex<VecDeque<mpsc::UnboundedReceiver<EventoMotor>>>,
    proceso: Arc<Semaphore>,
    cierre: Arc<Semaphore>,
}

impl FabricaMotor for FabricaGuion {
    type Motor = MotorGuion;

    fn iniciar(
        &self,
        _almacen: Arc<Mutex<Almacen>>,
        _hilo: HiloId,
        config: ConfigAgente,
    ) -> impl Future<Output = Result<MotorGuion, ErrorMotor>> {
        assert!(matches!(config, ConfigAgente::Claude(_)));
        self.inicios.fetch_add(1, Ordering::SeqCst);
        let eventos = self.eventos.lock().unwrap().pop_front();
        let registro = self.registro.clone();
        let proceso = self.proceso.clone();
        let cierre = self.cierre.clone();
        async move {
            let eventos = eventos.ok_or_else(|| ErrorMotor::EstadoInvalido("sin guion".into()))?;
            Ok(MotorGuion {
                eventos,
                lista: None,
                registro,
                proceso,
                cierre,
                activo: false,
            })
        }
    }
}

struct Escena {
    puente: PuenteMotor,
    avisos: mpsc::UnboundedReceiver<NotificacionHilo>,
    hilo: HiloId,
    almacen: Arc<Mutex<Almacen>>,
    inicios: Arc<AtomicUsize>,
    registro: Arc<Mutex<Registro>>,
    puertas: Puertas,
    guiones: Vec<mpsc::UnboundedSender<EventoMotor>>,
}

/// Puente con `motores` sesiones guionizadas; las puertas empiezan cerradas.
fn escena(motores: usize) -> Escena {
    let (almacen, hilo) = almacen_con_hilo();
    let inicios = Arc::new(AtomicUsize::new(0));
    let registro = Arc::new(Mutex::new(Registro::default()));
    let puertas = Puertas {
        proceso: Arc::new(Semaphore::new(0)),
        cierre: Arc::new(Semaphore::new(0)),
    };
    let mut guiones = Vec::new();
    let mut receptores = VecDeque::new();
    for _ in 0..motores {
        let (tx, rx) = mpsc::unbounded_channel();
        guiones.push(tx);
        receptores.push_back(rx);
    }
    let fabrica = FabricaGuion {
        inicios: inicios.clone(),
        registro: registro.clone(),
        eventos: Mutex::new(receptores),
        proceso: puertas.proceso.clone(),
        cierre: puertas.cierre.clone(),
    };
    let (puente, avisos) = PuenteMotor::nuevo(almacen.clone(), fabrica);
    Escena {
        puente,
        avisos,
        hilo,
        almacen,
        inicios,
        registro,
        puertas,
        guiones,
    }
}

impl Escena {
    async fn recibir(&mut self) -> NotificacionHilo {
        tokio::time::timeout(Duration::from_secs(5), self.avisos.recv())
            .await
            .expect("notificacion a tiempo")
            .expect("canal abierto")
    }

    /// Comprueba que no llega ningun aviso durante un rato.
    async fn sin_avisos(&mut self) -> Option<NotificacionHilo> {
        tokio::time::timeout(Duration::from_millis(150), self.avisos.recv())
            .await
            .ok()
            .flatten()
    }

    async fn esperar(&self, condicion: impl Fn(&Registro) -> bool) {
        let inicio = Instant::now();
        while !condicion(&self.registro.lock().unwrap()) {
            assert!(
                inicio.elapsed() < Duration::from_secs(5),
                "la condicion no se cumplio a tiempo"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn enviar(&self, texto: &str) {
        self.puente.enviar(OrdenHilo::EnviarMensaje {
            hilo: self.hilo,
            contenido: texto.into(),
        });
    }

    /// Abre todas las puertas para que el puente pueda apagarse.
    fn abrir(&self) {
        self.puertas.proceso.add_permits(MUCHOS);
        self.puertas.cierre.add_permits(MUCHOS);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn un_mensaje_tras_cerrarse_la_sesion_espera_al_cierre_anterior() {
    let mut e = escena(2);
    let hilo = e.hilo;
    let mut modelo = ModeloHilo::cargar(&e.almacen.lock().unwrap(), hilo).expect("cargar");

    modelo.marcar_envio_iniciado("uno");
    e.enviar("uno");
    let n = e.recibir().await;
    assert_eq!(n, NotificacionHilo::TurnoIniciado { hilo });
    modelo.aplicar_notificacion(&n);

    // El agente termina: la sesion empieza a cerrarse y se queda en el cierre.
    e.guiones[0] = mpsc::unbounded_channel().0;
    e.puertas.proceso.add_permits(1);
    e.esperar(|r| r.cierres_iniciados == 1).await;

    modelo.marcar_envio_iniciado("dos");
    e.enviar("dos");
    let aviso_durante_cierre = e.sin_avisos().await;
    let inicios_durante_cierre = e.inicios.load(Ordering::SeqCst);
    e.puertas.cierre.add_permits(1);
    assert_eq!(
        inicios_durante_cierre, 1,
        "no puede haber dos sesiones del mismo hilo a la vez"
    );
    assert_eq!(aviso_durante_cierre, None);

    // La sesion se reemplaza sin avisar de un cierre que abortaria el turno
    // que la vista ya dio por iniciado.
    let n = e.recibir().await;
    assert_eq!(n, NotificacionHilo::TurnoIniciado { hilo });
    modelo.aplicar_notificacion(&n);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);
    assert_eq!(e.sin_avisos().await, None);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);
    assert_eq!(e.inicios.load(Ordering::SeqCst), 2);
    assert_eq!(
        e.registro.lock().unwrap().mensajes,
        vec!["uno".to_owned(), "dos".to_owned()]
    );

    e.abrir();
    drop(e.puente);
}

#[tokio::test(flavor = "current_thread")]
async fn un_mensaje_que_llega_mientras_la_sesion_termina_no_se_pierde() {
    let mut e = escena(2);
    let hilo = e.hilo;
    e.puertas.cierre.add_permits(MUCHOS);

    e.enviar("uno");
    assert_eq!(e.recibir().await, NotificacionHilo::TurnoIniciado { hilo });

    // El fin del agente queda a medio procesar y entretanto llega otro mensaje.
    e.guiones[0] = mpsc::unbounded_channel().0;
    e.esperar(|r| r.procesando == 1).await;
    e.enviar("dos");
    tokio::time::sleep(Duration::from_millis(50)).await;
    e.puertas.proceso.add_permits(1);

    assert_eq!(e.recibir().await, NotificacionHilo::TurnoIniciado { hilo });
    assert_eq!(e.inicios.load(Ordering::SeqCst), 2);
    assert_eq!(
        e.registro.lock().unwrap().mensajes,
        vec!["uno".to_owned(), "dos".to_owned()]
    );

    // Sin nada pendiente, el fin de la sesion si se avisa.
    e.guiones[1] = mpsc::unbounded_channel().0;
    e.puertas.proceso.add_permits(1);
    assert_eq!(e.recibir().await, NotificacionHilo::SesionCerrada { hilo });
    assert_eq!(e.registro.lock().unwrap().cierres, 2);

    e.abrir();
    drop(e.puente);
}

#[tokio::test(flavor = "current_thread")]
async fn interrumpir_no_corta_la_salida_que_se_esta_procesando() {
    let mut e = escena(1);
    let hilo = e.hilo;
    e.puertas.cierre.add_permits(MUCHOS);

    e.enviar("uno");
    assert_eq!(e.recibir().await, NotificacionHilo::TurnoIniciado { hilo });

    // Una salida queda a mitad de procesarse cuando llega la interrupcion.
    e.guiones[0].send(parcial("a")).unwrap();
    e.esperar(|r| r.procesando == 1).await;
    e.puente.enviar(OrdenHilo::InterrumpirTurno { hilo });
    tokio::time::sleep(Duration::from_millis(50)).await;
    e.puertas.proceso.add_permits(1);

    assert_eq!(
        e.recibir().await,
        NotificacionHilo::Evento {
            hilo,
            evento: parcial("a")
        }
    );
    assert_eq!(
        e.recibir().await,
        NotificacionHilo::TurnoInterrumpido { hilo }
    );
    {
        let r = e.registro.lock().unwrap();
        assert_eq!((r.procesando, r.procesados, r.interrupciones), (1, 1, 1));
    }

    // Mientras se espera salida, una orden se atiende enseguida y la salida
    // que llega despues tampoco se pierde.
    e.enviar("dos");
    let antes = Instant::now();
    assert_eq!(e.recibir().await, NotificacionHilo::TurnoIniciado { hilo });
    e.puente.enviar(OrdenHilo::InterrumpirTurno { hilo });
    assert_eq!(
        e.recibir().await,
        NotificacionHilo::TurnoInterrumpido { hilo }
    );
    assert!(antes.elapsed() < Duration::from_secs(1));
    e.puertas.proceso.add_permits(1);
    e.guiones[0].send(parcial("b")).unwrap();
    assert_eq!(
        e.recibir().await,
        NotificacionHilo::Evento {
            hilo,
            evento: parcial("b")
        }
    );

    e.abrir();
    drop(e.puente);
}
