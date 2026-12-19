//! movie-match: rates upcoming movies by how likely you are to enjoy them.

pub mod benchmark;
pub mod cache;
pub mod catalog;
pub mod config;
pub mod dates;
pub mod evaluate;
pub mod features;
pub mod fetch;
pub mod filter;
pub mod import;
pub mod letterboxd;
pub mod movielens;
pub mod profile;
pub mod quality;
pub mod recommend;
pub mod resync;
pub mod scoring;
pub mod shift;
pub mod store;
pub mod tfidf;
pub mod tmdb;
pub mod watch;
