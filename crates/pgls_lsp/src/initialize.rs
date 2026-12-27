//! What the first message of a client says about the process it needs.

use serde::Deserialize;
use tower_lsp_server::ls_types::InitializeParams;

#[derive(Deserialize)]
struct Initialize {
    params: InitializeParams,
}

/// Whether the session of a client whose first message is `message` looks for the configuration in
/// the working directory of the process, as the message names no folder: neither workspace folders
/// nor a root that is a path (see `Session::load_workspace_settings`).
///
/// True for a message that isn't a valid `initialize`, of which nothing is known.
pub fn uses_working_directory(message: &[u8]) -> bool {
    let Ok(Initialize { params }) = serde_json::from_slice(message) else {
        return true;
    };
    #[allow(
        deprecated,
        reason = "reads `root_uri` of clients that send no workspace folders"
    )]
    let root = params.root_uri;
    params.workspace_folders.is_none()
        && root.and_then(|uri| uri.to_file_path().map(drop)).is_none()
}

#[cfg(test)]
mod tests {
    use super::uses_working_directory;
    use serde_json::json;

    #[test]
    fn only_a_client_without_a_folder_uses_the_working_directory() {
        let folder = if cfg!(windows) {
            "file:///c:/project"
        } else {
            "file:///project"
        };
        for (params, expected) in [
            (json!({}), true),
            (json!({ "rootUri": null, "workspaceFolders": null }), true),
            (json!({ "rootUri": "untitled:project" }), true),
            (json!({ "rootUri": folder }), false),
            (
                json!({ "workspaceFolders": [{ "uri": folder, "name": "a" }] }),
                false,
            ),
            // The session then has no project, not that of the working directory.
            (json!({ "workspaceFolders": [] }), false),
        ] {
            let mut params = params;
            params["capabilities"] = json!({});
            let message =
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params });
            let message = message.to_string();
            assert_eq!(
                uses_working_directory(message.as_bytes()),
                expected,
                "{message}"
            );
        }
        assert!(uses_working_directory(b"{"));
    }
}
