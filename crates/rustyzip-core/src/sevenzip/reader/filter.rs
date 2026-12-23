use sevenz_rust2::{Coder, EncoderMethod};

use crate::filters::Filter;

/// `None` if the method is no filter that changes data in place.
pub(super) fn filter_of(coder: &Coder) -> Option<Filter> {
    match (coder.encoder_method_id(), coder.properties()) {
        (EncoderMethod::ID_BCJ_X86, []) => Some(Filter::X86),
        (EncoderMethod::ID_BCJ_ARM, []) => Some(Filter::Arm),
        (EncoderMethod::ID_BCJ_ARM_THUMB, []) => Some(Filter::ArmThumb),
        (EncoderMethod::ID_BCJ_ARM64, []) => Some(Filter::Arm64),
        (EncoderMethod::ID_BCJ_IA64, []) => Some(Filter::Ia64),
        (EncoderMethod::ID_BCJ_PPC, []) => Some(Filter::PowerPc),
        (EncoderMethod::ID_BCJ_RISCV, []) => Some(Filter::RiscV),
        (EncoderMethod::ID_BCJ_SPARC, []) => Some(Filter::Sparc),
        (EncoderMethod::ID_DELTA, &[property]) => Some(Filter::Delta { distance: usize::from(property) + 1 }),
        _ => None,
    }
}
