//! Preferencia de apariencia: seguir al sistema o forzar una.

/// Apariencia visual efectiva.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Apariencia {
    Claro,
    Oscuro,
}

impl Apariencia {
    fn contraria(self) -> Self {
        match self {
            Self::Claro => Self::Oscuro,
            Self::Oscuro => Self::Claro,
        }
    }
}

/// Preferencia del usuario: `None` sigue al sistema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tema {
    forzada: Option<Apariencia>,
}

impl Tema {
    /// Apariencia que se debe dibujar dado lo que indica el sistema.
    pub fn efectiva(&self, sistema: Apariencia) -> Apariencia {
        self.forzada.unwrap_or(sistema)
    }

    /// Fuerza la apariencia contraria a la efectiva; si coincide con el
    /// sistema, vuelve a seguirlo.
    pub fn alternar(&mut self, sistema: Apariencia) {
        let nueva = self.efectiva(sistema).contraria();
        self.forzada = if nueva == sistema { None } else { Some(nueva) };
    }
}
