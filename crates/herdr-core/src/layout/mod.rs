//! Nearshell's layout: the list of items, which terminals each shows and how
//! they are split, and who may type into them.
mod convert;
pub mod edit;
pub mod load;
pub mod model;
pub mod owners;
pub mod reconcile;
pub mod store;

#[cfg(test)]
mod tests;
