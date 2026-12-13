//! Mantener el equipo despierto mientras haya turnos activos: un contador activa el bloqueo
//! con el primer turno y lo suelta con el último.

use std::sync::{Arc, Mutex};

/// Mecanismo que mantiene el equipo despierto mientras exista el valor devuelto.
pub trait Activador: Send + Sync + 'static {
    type Guardia: Send + 'static;
    fn activar(&self) -> Option<Self::Guardia>;
}

struct Estado<G> {
    turnos: usize,
    guardia: Option<G>,
}

/// Contador de turnos activos con bloqueo de reposo asociado.
pub struct Despierto<A: Activador> {
    activador: A,
    estado: Mutex<Estado<A::Guardia>>,
}

/// Turno activo: al soltarse el último, el equipo vuelve a poder dormir.
pub struct TurnoDespierto<A: Activador> {
    control: Arc<Despierto<A>>,
}

impl<A: Activador> Despierto<A> {
    pub fn con_activador(activador: A) -> Arc<Self> {
        Arc::new(Self {
            activador,
            estado: Mutex::new(Estado {
                turnos: 0,
                guardia: None,
            }),
        })
    }

    /// Registra un turno activo; el primero activa el bloqueo. Si no se puede activar,
    /// el turno se registra igual (el bloqueo es un favor, nunca un requisito).
    pub fn iniciar_turno(self: &Arc<Self>) -> TurnoDespierto<A> {
        let mut e = self.estado.lock().unwrap_or_else(|p| p.into_inner());
        if e.turnos == 0 {
            e.guardia = self.activador.activar();
        }
        e.turnos += 1;
        TurnoDespierto {
            control: Arc::clone(self),
        }
    }

    pub fn turnos_activos(&self) -> usize {
        self.estado.lock().unwrap_or_else(|p| p.into_inner()).turnos
    }

    pub fn bloqueo_activo(&self) -> bool {
        self.estado
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .guardia
            .is_some()
    }
}

impl<A: Activador> Drop for TurnoDespierto<A> {
    fn drop(&mut self) {
        let mut e = self
            .control
            .estado
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        e.turnos = e.turnos.saturating_sub(1);
        if e.turnos == 0 {
            e.guardia = None;
        }
    }
}

/// Propietario único del bloqueo de reposo a nivel de proceso. `SetThreadExecutionState` es
/// por hilo, así que un hilo dedicado crea y suelta el bloqueo; un contador compartido por
/// todos los gestores hace que solo la última liberación lo suelte.
#[cfg_attr(not(windows), allow(dead_code))]
mod propietario {
    use std::sync::mpsc::{Receiver, Sender, channel};
    #[cfg(windows)]
    use std::sync::{Mutex, OnceLock};

    pub enum Orden {
        /// Cuenta una referencia; responde si el bloqueo quedó activo.
        Activar(Sender<bool>),
        Soltar,
        #[cfg(test)]
        Consultar(Sender<(usize, bool)>),
    }

    /// Bucle del propietario: crea el bloqueo con la primera referencia y lo suelta con la última.
    pub fn bucle<G>(rx: Receiver<Orden>, crear: impl Fn() -> Option<G>) {
        let mut cuenta = 0usize;
        let mut guardia: Option<G> = None;
        while let Ok(orden) = rx.recv() {
            match orden {
                Orden::Activar(respuesta) => {
                    if guardia.is_none() {
                        guardia = crear();
                    }
                    cuenta += 1;
                    let _ = respuesta.send(guardia.is_some());
                }
                Orden::Soltar => {
                    cuenta = cuenta.saturating_sub(1);
                    if cuenta == 0 {
                        guardia = None;
                    }
                }
                #[cfg(test)]
                Orden::Consultar(respuesta) => {
                    let _ = respuesta.send((cuenta, guardia.is_some()));
                }
            }
        }
    }

    /// Referencia al bloqueo del proceso; al soltarse resta una referencia.
    pub struct Referencia {
        canal: Sender<Orden>,
    }

    impl Referencia {
        pub fn nueva(canal: &Sender<Orden>) -> Option<Self> {
            let (tx, rx) = channel();
            canal.send(Orden::Activar(tx)).ok()?;
            if rx.recv().ok()? {
                Some(Self {
                    canal: canal.clone(),
                })
            } else {
                // Sin bloqueo: se devuelve la referencia contada.
                let _ = canal.send(Orden::Soltar);
                None
            }
        }
    }

    impl Drop for Referencia {
        fn drop(&mut self) {
            let _ = self.canal.send(Orden::Soltar);
        }
    }

    /// Canal del hilo propietario del proceso, creado bajo demanda.
    #[cfg(windows)]
    pub fn global() -> Option<Sender<Orden>> {
        static CANAL: OnceLock<Option<Mutex<Sender<Orden>>>> = OnceLock::new();
        CANAL
            .get_or_init(|| {
                let (tx, rx) = channel();
                std::thread::Builder::new()
                    .name("aether-despierto".into())
                    .spawn(move || {
                        bucle(rx, || {
                            keepawake::Builder::default()
                                .idle(true)
                                .reason("Turno de agente en curso")
                                .app_name("Aether")
                                .create()
                                .ok()
                        })
                    })
                    .ok()
                    .map(|_| Mutex::new(tx))
            })
            .as_ref()
            .map(|m| m.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    #[cfg(not(windows))]
    pub fn global() -> Option<Sender<Orden>> {
        None
    }

    #[cfg(test)]
    pub mod pruebas {
        use super::*;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        pub struct Marca(Arc<AtomicUsize>);
        impl Drop for Marca {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn estado(canal: &Sender<Orden>) -> (usize, bool) {
            let (tx, rx) = channel();
            canal.send(Orden::Consultar(tx)).unwrap();
            rx.recv().unwrap()
        }

        fn lanzar() -> (Sender<Orden>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
            let creados = Arc::new(AtomicUsize::new(0));
            let soltados = Arc::new(AtomicUsize::new(0));
            let (tx, rx) = channel();
            let (c, s) = (Arc::clone(&creados), Arc::clone(&soltados));
            std::thread::spawn(move || {
                bucle(rx, || {
                    c.fetch_add(1, Ordering::SeqCst);
                    Some(Marca(Arc::clone(&s)))
                })
            });
            (tx, creados, soltados)
        }

        fn prueba_orden(primero_t1: bool) {
            let (tx, creados, soltados) = lanzar();
            let t1 = Referencia::nueva(&tx).unwrap();
            let t2 = Referencia::nueva(&tx).unwrap();
            assert_eq!(estado(&tx), (2, true));
            assert_eq!(creados.load(Ordering::SeqCst), 1);
            if primero_t1 {
                drop(t1);
                assert_eq!(estado(&tx), (1, true));
                assert_eq!(soltados.load(Ordering::SeqCst), 0);
                drop(t2);
            } else {
                drop(t2);
                assert_eq!(estado(&tx), (1, true));
                assert_eq!(soltados.load(Ordering::SeqCst), 0);
                drop(t1);
            }
            assert_eq!(estado(&tx), (0, false));
            assert_eq!(soltados.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn soltar_en_orden_de_alta_solo_libera_el_ultimo() {
            prueba_orden(true);
        }

        #[test]
        fn soltar_en_orden_inverso_solo_libera_el_ultimo() {
            prueba_orden(false);
        }

        #[test]
        fn reactiva_tras_soltar_todo() {
            let (tx, creados, soltados) = lanzar();
            drop(Referencia::nueva(&tx).unwrap());
            let t = Referencia::nueva(&tx).unwrap();
            assert_eq!(creados.load(Ordering::SeqCst), 2);
            assert_eq!(soltados.load(Ordering::SeqCst), 1);
            drop(t);
            assert_eq!(estado(&tx), (0, false));
        }

        #[test]
        fn sin_bloqueo_no_deja_referencias_contadas() {
            let (tx, rx) = channel();
            std::thread::spawn(move || bucle(rx, || None::<()>));
            assert!(Referencia::nueva(&tx).is_none());
            assert_eq!(estado(&tx), (0, false));
        }
    }
}

/// Activador real: solo en Windows; en otras plataformas no hace nada. Todos los gestores
/// comparten un único bloqueo por proceso, creado y liberado siempre en el mismo hilo.
pub struct ActivadorSistema;

impl Activador for ActivadorSistema {
    type Guardia = propietario::Referencia;

    fn activar(&self) -> Option<Self::Guardia> {
        propietario::Referencia::nueva(&propietario::global()?)
    }
}

impl Despierto<ActivadorSistema> {
    pub fn nuevo() -> Arc<Self> {
        Self::con_activador(ActivadorSistema)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Cuenta(Arc<AtomicUsize>);
    struct Marca(Arc<AtomicUsize>);

    impl Activador for Cuenta {
        type Guardia = Marca;
        fn activar(&self) -> Option<Marca> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(Marca(Arc::clone(&self.0)))
        }
    }
    impl Drop for Marca {
        fn drop(&mut self) {
            self.0.fetch_sub(100, Ordering::SeqCst);
        }
    }

    #[test]
    fn activa_con_el_primero_y_suelta_con_el_ultimo() {
        let c = Arc::new(AtomicUsize::new(0));
        let d = Despierto::con_activador(Cuenta(Arc::clone(&c)));
        assert!(!d.bloqueo_activo());
        let a = d.iniciar_turno();
        let b = d.iniciar_turno();
        assert_eq!(c.load(Ordering::SeqCst), 1, "una sola activacion");
        assert_eq!(d.turnos_activos(), 2);
        drop(a);
        assert!(d.bloqueo_activo());
        drop(b);
        assert!(!d.bloqueo_activo());
        assert_eq!(d.turnos_activos(), 0);
        assert_eq!(c.load(Ordering::SeqCst), 1usize.wrapping_sub(100));
    }

    #[test]
    fn reactiva_tras_soltar_todos() {
        let c = Arc::new(AtomicUsize::new(0));
        let d = Despierto::con_activador(Cuenta(Arc::clone(&c)));
        drop(d.iniciar_turno());
        let t = d.iniciar_turno();
        assert!(d.bloqueo_activo());
        drop(t);
    }

    #[test]
    fn el_sistema_no_falla_sin_bloqueo() {
        let d = Despierto::nuevo();
        let t = d.iniciar_turno();
        assert_eq!(d.turnos_activos(), 1);
        drop(t);
        assert_eq!(d.turnos_activos(), 0);
        assert!(!d.bloqueo_activo());
    }
}
