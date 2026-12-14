//! The stemmers PostgreSQL 19 builds otherwise than 18.6 (Snowball 3.0.0's), each in a module of
//! its own; English's is its parent's.

pub(super) mod dutch;
pub(super) mod french;
pub(super) mod german;
pub(super) mod lithuanian;
pub(super) mod norwegian;
pub(super) mod spanish;
pub(super) mod swedish;
