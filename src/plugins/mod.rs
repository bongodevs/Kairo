mod codec;
mod install;
mod loader;
mod runtime;
mod source;

pub(crate) use loader::Plugins;

#[cfg(test)]
mod tests;
