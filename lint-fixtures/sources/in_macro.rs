// std::fs inside a macro's input, which no compiler pass of the host sees.
cfg_select! {
    target_os = "hermit" => {
        use std::{fs as storage, io};
    }
    _ => {}
}
