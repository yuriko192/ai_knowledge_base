mod config;
mod io;
mod project;

pub use config::{
    AuthConfig, AuthKdfParams, ConfluenceConfig, ConfluenceProfileConfig, EmbeddingsConfig,
    McpAccess, RootBlock, RootConfig, ServerConfig, load_or_create_root_config, load_root_config,
    save_root_config, write_root_block,
};
pub use io::{
    to_yaml, write_bytes_atomic, write_in_existing_dir, write_new_file, write_yaml_atomic,
};
pub use project::{
    ProjectConfig, SubprojectConfig, load_project_config, save_project_config, write_project_id,
};
