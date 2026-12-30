//! The steps behind each command.

mod build;
mod containers;
mod images;
mod inspect;
mod names;
mod pull;
mod run;
mod settings;
mod stage;

pub use build::{BuildEvent, BuildOptions, build};
pub use containers::{ContainerList, list_containers, remove_container};
pub use images::{ImageRow, RemovedImage, list_images, remove_image};
pub use inspect::inspect;
pub use pull::{PullEvent, pull};
pub use run::{RunEvent, RunOptions, run};
pub use settings::Overrides;
