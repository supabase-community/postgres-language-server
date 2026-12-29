use convert_case::{Case, Casing};
use prost_reflect::{Kind, MessageDescriptor};

/// `pg_query.proto` of the libpg_query submodule that `pgls_query` builds, so the nodes always match the parser.
/// Embedded by a relative path rather than read at a path from a build script: rustc then rebuilds
/// the macros when the file changes, and their build doesn't depend on where the checkout is, so mbx
/// restores it, and everything built with them, in every checkout and worktree.
const PG_QUERY_PROTO: &str =
    include_str!("../../pgls_query/vendor/libpg_query/protobuf/pg_query.proto");

const PG_QUERY_PROTO_NAME: &str = "pg_query.proto";

/// Resolves [`PG_QUERY_PROTO_NAME`] to [`PG_QUERY_PROTO`]; the file imports nothing.
struct EmbeddedProto;

impl protox::file::FileResolver for EmbeddedProto {
    fn open_file(&self, name: &str) -> Result<protox::file::File, protox::Error> {
        if name == PG_QUERY_PROTO_NAME {
            protox::file::File::from_source(name, PG_QUERY_PROTO)
        } else {
            Err(protox::Error::file_not_found(name))
        }
    }
}

pub(crate) struct ProtoAnalyzer {
    /// The `Node` message, whose oneof lists every node type.
    node: MessageDescriptor,
}

pub(crate) struct EnumVariant {
    pub name: String,
    /// True when the message behind this variant carries a `location` field, which holds the byte
    /// offset of the node in the original statement.
    pub has_location: bool,
}

impl ProtoAnalyzer {
    /// Compiles [`PG_QUERY_PROTO`]. A failure is a `compile_error!` for the macro to return.
    pub(crate) fn load() -> Result<Self, proc_macro::TokenStream> {
        Self::compile().map_err(|error| {
            let message = format!("failed to compile pg_query.proto: {error}");
            quote::quote! { compile_error!(#message); }.into()
        })
    }

    fn compile() -> Result<Self, String> {
        let mut compiler = protox::Compiler::with_file_resolver(EmbeddedProto);
        compiler
            .open_file(PG_QUERY_PROTO_NAME)
            .map_err(|error| error.to_string())?;
        let pool = compiler.descriptor_pool();
        let node = pool
            .get_message_by_name(".pg_query.Node")
            .ok_or("the Node message is missing")?;

        Ok(ProtoAnalyzer { node })
    }

    pub(crate) fn enum_variants(&self) -> Vec<EnumVariant> {
        let mut variants = Vec::new();
        for field in self.node.fields() {
            // The prost-generated variant name is derived from the field name using snake_case to PascalCase conversion
            // For example: ctesearch_clause -> CtesearchClause
            let field_name = field.name();
            let variant_name = field_name.to_case(Case::Pascal);

            let has_location = match field.kind() {
                Kind::Message(message) => message
                    .get_field_by_name("location")
                    .is_some_and(|location| matches!(location.kind(), Kind::Int32)),
                _ => false,
            };

            variants.push(EnumVariant {
                name: variant_name,
                has_location,
            });
        }

        variants
    }
}
