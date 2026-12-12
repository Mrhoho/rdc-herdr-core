//! Nearshell's layout: which terminals each Space and tab shows, how they
//! are split, and who may type into them.
pub mod edit;
pub mod model;
pub mod owners;
pub mod reconcile;
pub mod store;

#[cfg(test)]
mod tests;
