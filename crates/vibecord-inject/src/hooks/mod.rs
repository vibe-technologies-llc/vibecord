mod mutex_probe;

use crate::registry::Hook;

pub fn builtin() -> Vec<Box<dyn Hook>> {
    vec![Box::new(mutex_probe::MutexProbe)]
}
