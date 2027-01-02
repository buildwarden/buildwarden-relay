// std::fs inside a macro's input, which no compiler pass of the host sees.
cfg_select! {
    windows => {
        use std::{fs as storage, io};
    }
    _ => {}
}
