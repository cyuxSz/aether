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

/// Activador real: solo en Windows; en otras plataformas no hace nada.
pub struct ActivadorSistema;

impl Activador for ActivadorSistema {
    #[cfg(windows)]
    type Guardia = keepawake::KeepAwake;
    #[cfg(not(windows))]
    type Guardia = ();

    fn activar(&self) -> Option<Self::Guardia> {
        #[cfg(windows)]
        {
            keepawake::Builder::default()
                .idle(true)
                .reason("Turno de agente en curso")
                .app_name("Aether")
                .create()
                .ok()
        }
        #[cfg(not(windows))]
        {
            None
        }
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
