//! Modelo de la barra lateral: filas ordenadas, cursor y seleccion.

use aether_core::dominio::EstadoHilo;
use aether_core::ids::{HiloId, ProyectoId};
use aether_core::orquestador::Estado;

/// Una fila de la barra: encabezado de proyecto o hilo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fila {
    Proyecto {
        id: ProyectoId,
        nombre: String,
    },
    Hilo {
        id: HiloId,
        titulo: String,
        estado: EstadoHilo,
    },
}

/// Filas visibles mas el cursor de teclado y el hilo abierto.
#[derive(Clone, Debug, Default)]
pub struct ModeloBarra {
    filas: Vec<Fila>,
    cursor: Option<HiloId>,
    seleccionado: Option<HiloId>,
}

fn construir_filas(estado: &Estado) -> Vec<Fila> {
    let mut proyectos: Vec<_> = estado.proyectos().collect();
    proyectos.sort_by_cached_key(|p| (p.nombre.to_lowercase(), p.id));
    let mut filas = Vec::new();
    for p in proyectos {
        filas.push(Fila::Proyecto {
            id: p.id,
            nombre: p.nombre.clone(),
        });
        let mut hilos: Vec<_> = estado.hilos().filter(|h| h.proyecto == p.id).collect();
        hilos.sort_by_key(|h| std::cmp::Reverse(h.id));
        for h in hilos {
            filas.push(Fila::Hilo {
                id: h.id,
                titulo: h.titulo.clone(),
                estado: h.estado,
            });
        }
    }
    filas
}

impl ModeloBarra {
    pub fn desde_estado(estado: &Estado) -> Self {
        let mut modelo = Self::default();
        modelo.actualizar(estado);
        modelo
    }

    /// Reconstruye las filas conservando cursor y seleccion si siguen existiendo.
    pub fn actualizar(&mut self, estado: &Estado) {
        self.filas = construir_filas(estado);
        if self.seleccionado.is_some_and(|id| !self.existe(id)) {
            self.seleccionado = None;
        }
        if self.cursor.is_none_or(|id| !self.existe(id)) {
            let primero = self.hilos().next();
            self.cursor = primero;
        }
    }

    fn hilos(&self) -> impl Iterator<Item = HiloId> + '_ {
        self.filas.iter().filter_map(|f| match f {
            Fila::Hilo { id, .. } => Some(*id),
            Fila::Proyecto { .. } => None,
        })
    }

    fn existe(&self, buscado: HiloId) -> bool {
        self.hilos().any(|id| id == buscado)
    }

    pub fn filas(&self) -> &[Fila] {
        &self.filas
    }

    pub fn esta_vacio(&self) -> bool {
        self.filas.is_empty()
    }

    pub fn cursor(&self) -> Option<HiloId> {
        self.cursor
    }

    pub fn indice_cursor(&self) -> Option<usize> {
        let cursor = self.cursor?;
        self.filas
            .iter()
            .position(|f| matches!(f, Fila::Hilo { id, .. } if *id == cursor))
    }

    pub fn seleccionado(&self) -> Option<HiloId> {
        self.seleccionado
    }

    pub fn titulo_seleccionado(&self) -> Option<&str> {
        let elegido = self.seleccionado?;
        self.filas.iter().find_map(|f| match f {
            Fila::Hilo { id, titulo, .. } if *id == elegido => Some(titulo.as_str()),
            _ => None,
        })
    }

    pub fn mover_arriba(&mut self) {
        self.mover(false);
    }

    pub fn mover_abajo(&mut self) {
        self.mover(true);
    }

    fn mover(&mut self, abajo: bool) {
        let ids: Vec<HiloId> = self.hilos().collect();
        let Some(pos) = self.cursor.and_then(|c| ids.iter().position(|i| *i == c)) else {
            return;
        };
        let nueva = if abajo {
            (pos + 1).min(ids.len() - 1)
        } else {
            pos.saturating_sub(1)
        };
        self.cursor = Some(ids[nueva]);
    }

    /// Enter: selecciona el hilo bajo el cursor.
    pub fn activar(&mut self) -> Option<HiloId> {
        self.seleccionado = self.cursor;
        self.seleccionado
    }

    /// Clic: mueve cursor y seleccion al hilo dado. `false` si no existe.
    pub fn seleccionar(&mut self, id: HiloId) -> bool {
        if !self.existe(id) {
            return false;
        }
        self.cursor = Some(id);
        self.seleccionado = Some(id);
        true
    }
}
