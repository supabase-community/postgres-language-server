//! What the first message of a client says about the process it needs.

use serde::Deserialize;
use tower_lsp_server::ls_types::{InitializeParams, Uri};

#[derive(Deserialize)]
struct Initialize {
    params: InitializeParams,
}

/// Whether the session of a client whose first message is `message` reads the working directory of
/// the process to find the configuration (see `Session::load_workspace_settings`): the message names
/// neither workspace folders nor a root, or one of them is a relative path, as of `untitled:a`.
///
/// True for a message that isn't a valid `initialize`, of which nothing is known.
pub fn uses_working_directory(message: &[u8]) -> bool {
    let Ok(Initialize { params }) = serde_json::from_slice(message) else {
        return true;
    };
    let is_relative = |uri: &Uri| uri.to_file_path().is_some_and(|path| path.is_relative());
    #[allow(
        deprecated,
        reason = "reads `root_uri` of clients that send no workspace folders"
    )]
    let root = params.root_uri;
    match params.workspace_folders {
        Some(folders) => folders.iter().any(|folder| is_relative(&folder.uri)),
        None => root.is_none_or(|uri| uri.to_file_path().is_none() || is_relative(&uri)),
    }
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
            (
                json!({ "workspaceFolders": [
                    { "uri": folder, "name": "a" },
                    { "uri": "untitled:project", "name": "b" },
                ] }),
                true,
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
