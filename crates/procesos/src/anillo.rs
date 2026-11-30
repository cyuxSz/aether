//! Buffer circular de bytes con tope fijo.

use std::collections::VecDeque;

pub(crate) struct Anillo {
    datos: VecDeque<u8>,
    tope: usize,
}

impl Anillo {
    pub(crate) fn new(tope: usize) -> Self {
        Self {
            datos: VecDeque::new(),
            tope,
        }
    }

    pub(crate) fn empujar(&mut self, bytes: &[u8]) {
        if bytes.len() >= self.tope {
            self.datos.clear();
            self.datos.extend(&bytes[bytes.len() - self.tope..]);
            return;
        }
        let exceso = (self.datos.len() + bytes.len()).saturating_sub(self.tope);
        self.datos.drain(..exceso);
        self.datos.extend(bytes);
    }

    pub(crate) fn texto(&self) -> String {
        let (a, b) = self.datos.as_slices();
        let mut v = Vec::with_capacity(self.datos.len());
        v.extend_from_slice(a);
        v.extend_from_slice(b);
        String::from_utf8_lossy(&v).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::Anillo;

    #[test]
    fn conserva_lo_ultimo() {
        let mut a = Anillo::new(5);
        a.empujar(b"abc");
        a.empujar(b"defg");
        assert_eq!(a.texto(), "cdefg");
        a.empujar(b"0123456789");
        assert_eq!(a.texto(), "56789");
    }
}
