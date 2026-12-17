//! Data Address Generators (`DAG1` and `DAG2`) with circular modulo and bit-reverse addressing
//! for [`Adsp21xx`].

use crate::{Adsp21xx, mstat};

impl Adsp21xx {
    /// Return the effective 14-bit address for index register `i_idx` (`0..=7`), applying
    /// 14-bit bit-reversal for DAG1 (`0..=3`) when `MSTAT.BIT_REV` is set.
    #[inline]
    #[must_use]
    pub(crate) fn dag_effective_addr(&self, i_idx: usize) -> u16 {
        let addr = self.i[i_idx] & 0x3FFF;
        if i_idx < 4 && (self.mstat & mstat::BIT_REV) != 0 {
            addr.reverse_bits() >> 2
        } else {
            addr
        }
    }

    /// Post-modify `I[i_idx]` by `M[m_idx]` modulo `L[i_idx]` (when `L != 0`).
    ///
    /// Returns `true` if a circular buffer wrap-around occurred (used by SPORT autobuffer DMA
    /// to trigger end-of-buffer interrupts).
    #[inline]
    pub(crate) fn dag_modify(&mut self, i_idx: usize, m_idx: usize) -> bool {
        let i_val = self.i[i_idx] & 0x3FFF;
        let m_raw = self.m[m_idx] & 0x3FFF;
        let l_val = self.l[i_idx] & 0x3FFF;

        if l_val == 0 {
            self.i[i_idx] = i_val.wrapping_add(m_raw) & 0x3FFF;
            return false;
        }

        // Sign-extend 14-bit M to i32.
        let m_signed = i32::from(((m_raw << 2) as i16) >> 2);
        // Alignment block B = smallest power of 2 >= L.
        let block = u32::from(l_val).next_power_of_two() as u16;
        let base = i_val & !(block.wrapping_sub(1));
        let base_i = i32::from(base);
        let len_i = i32::from(l_val);
        let upper_i = base_i + len_i;

        let mut next = i32::from(i_val) + m_signed;
        let mut wrapped = false;
        if next >= upper_i {
            next -= len_i;
            wrapped = true;
        } else if next < base_i {
            next += len_i;
            wrapped = true;
        }

        self.i[i_idx] = (next as u16) & 0x3FFF;
        wrapped
    }

    /// Fetch the effective address from `I[i_idx]` and then post-modify `I[i_idx]` by `M[m_idx]`.
    #[inline]
    pub(crate) fn dag_addr_and_modify(&mut self, i_idx: usize, m_idx: usize) -> u16 {
        let addr = self.dag_effective_addr(i_idx);
        let _ = self.dag_modify(i_idx, m_idx);
        addr
    }
}
