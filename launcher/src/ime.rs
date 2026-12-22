//! The Launcher adapter for the shared rayui input-method engine.

use crate::input::Action;
pub use rayui::ime::{Ime, ImeAction, Mode, PAGE_SIZE};

/// Maps Gizlet controller actions to the shared IME controls. The Launcher
/// keeps its own D-pad, purpose and candidate-strip presentation, while the
/// composition and dictionary logic lives in rayui for every app to reuse.
pub fn action(action: Action) -> Option<ImeAction> {
    Some(match action {
        Action::Select => ImeAction::CycleLanguage,
        Action::X => ImeAction::Cancel,
        Action::L => ImeAction::PreviousCandidate,
        Action::R => ImeAction::NextCandidate,
        Action::L2 => ImeAction::PreviousPage,
        Action::R2 => ImeAction::NextPage,
        _ => return None,
    })
}
