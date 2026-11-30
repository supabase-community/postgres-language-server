//! The keywords that name an object type in DDL: `DROP MATERIALIZED VIEW`, `COMMENT ON TEXT
//! SEARCH PARSER`, `ALTER FOREIGN DATA WRAPPER ... OWNER TO`, ..., and the name of an object of
//! a type.

use pgls_query::protobuf::ObjectType;

use crate::nodes::prelude::*;

/// The keywords that name `object_type`, or `None` for a type that no statement names with
/// keywords of its own, such as the members of an operator family.
///
/// A foreign server is `SERVER`. GRANT and SECURITY LABEL name it `FOREIGN SERVER` instead.
pub(crate) fn object_type_keywords(object_type: ObjectType) -> Option<&'static str> {
    let keywords = match object_type {
        ObjectType::ObjectAccessMethod => "ACCESS METHOD",
        ObjectType::ObjectAggregate => "AGGREGATE",
        ObjectType::ObjectCast => "CAST",
        ObjectType::ObjectColumn => "COLUMN",
        ObjectType::ObjectCollation => "COLLATION",
        ObjectType::ObjectConversion => "CONVERSION",
        ObjectType::ObjectDatabase => "DATABASE",
        ObjectType::ObjectDomain => "DOMAIN",
        ObjectType::ObjectDomconstraint | ObjectType::ObjectTabconstraint => "CONSTRAINT",
        ObjectType::ObjectEventTrigger => "EVENT TRIGGER",
        ObjectType::ObjectExtension => "EXTENSION",
        ObjectType::ObjectFdw => "FOREIGN DATA WRAPPER",
        ObjectType::ObjectForeignServer => "SERVER",
        ObjectType::ObjectForeignTable => "FOREIGN TABLE",
        ObjectType::ObjectFunction => "FUNCTION",
        ObjectType::ObjectIndex => "INDEX",
        ObjectType::ObjectLanguage => "LANGUAGE",
        ObjectType::ObjectLargeobject => "LARGE OBJECT",
        ObjectType::ObjectMatview => "MATERIALIZED VIEW",
        ObjectType::ObjectOpclass => "OPERATOR CLASS",
        ObjectType::ObjectOperator => "OPERATOR",
        ObjectType::ObjectOpfamily => "OPERATOR FAMILY",
        ObjectType::ObjectParameterAcl => "PARAMETER",
        ObjectType::ObjectPolicy => "POLICY",
        ObjectType::ObjectProcedure => "PROCEDURE",
        ObjectType::ObjectPublication => "PUBLICATION",
        ObjectType::ObjectRole => "ROLE",
        ObjectType::ObjectRoutine => "ROUTINE",
        ObjectType::ObjectRule => "RULE",
        ObjectType::ObjectSchema => "SCHEMA",
        ObjectType::ObjectSequence => "SEQUENCE",
        ObjectType::ObjectSubscription => "SUBSCRIPTION",
        ObjectType::ObjectStatisticExt => "STATISTICS",
        ObjectType::ObjectTable => "TABLE",
        ObjectType::ObjectTablespace => "TABLESPACE",
        ObjectType::ObjectTransform => "TRANSFORM",
        ObjectType::ObjectTrigger => "TRIGGER",
        ObjectType::ObjectTsconfiguration => "TEXT SEARCH CONFIGURATION",
        ObjectType::ObjectTsdictionary => "TEXT SEARCH DICTIONARY",
        ObjectType::ObjectTsparser => "TEXT SEARCH PARSER",
        ObjectType::ObjectTstemplate => "TEXT SEARCH TEMPLATE",
        ObjectType::ObjectType => "TYPE",
        ObjectType::ObjectUserMapping => "USER MAPPING",
        ObjectType::ObjectView => "VIEW",
        ObjectType::Undefined
        | ObjectType::ObjectAmop
        | ObjectType::ObjectAmproc
        | ObjectType::ObjectAttribute
        | ObjectType::ObjectDefault
        | ObjectType::ObjectDefacl
        | ObjectType::ObjectPublicationNamespace
        | ObjectType::ObjectPublicationRel => return None,
    };
    Some(keywords)
}

/// Emits `object`, an object of `object_type`, as COMMENT ON and ALTER EXTENSION name it: a cast
/// `(source AS target)`, an operator class `name USING method`, a constraint `name ON table`, ...
pub(crate) fn emit_object_name(e: &mut EventEmitter, object_type: ObjectType, object: &Node) {
    // For COLUMN, the object is a list of identifiers that should be dot-separated
    // e.g., "table.column" not "table, column"
    if object_type == ObjectType::ObjectColumn {
        emit_any_name(e, object);
    } else if object_type == ObjectType::ObjectCast {
        emit_cast_object(e, object);
    } else if object_type == ObjectType::ObjectTransform {
        emit_transform_object(e, object);
    } else if matches!(
        object_type,
        ObjectType::ObjectOpclass | ObjectType::ObjectOpfamily
    ) {
        match operator_class_parts(object) {
            Some((method, name)) => emit_operator_class_name(e, method, name),
            None => emit_node(e, object),
        }
    } else if matches!(
        object_type,
        ObjectType::ObjectAggregate | ObjectType::ObjectOperator
    ) {
        // An aggregate needs (*) for any arguments, an operator is written as is
        if let Some(NodeEnum::ObjectWithArgs(owa)) = object.node.as_ref() {
            crate::nodes::emit_object_with_args_as(
                e,
                owa,
                crate::nodes::ObjectArguments::of(object_type),
            );
        } else {
            emit_node(e, object);
        }
    } else if object_type == ObjectType::ObjectDomconstraint {
        // Format: CONSTRAINT constraint_name ON DOMAIN domain_name
        // The list has [TypeName(domain_name), constraint_name]
        if let Some(NodeEnum::List(list)) = object.node.as_ref() {
            if let [first, second] = list.items.as_slice() {
                // Emit constraint name first (second element)
                emit_node(e, second);
                e.line(LineType::SoftOrSpace);
                e.token(TokenKind::ON_KW);
                e.space();
                emit_keyword(e, "DOMAIN");
                e.space();
                // Then domain name (first element)
                emit_node(e, first);
            } else {
                emit_node(e, object);
            }
        } else {
            emit_node(e, object);
        }
    } else if object_type == ObjectType::ObjectTabconstraint {
        // Format: CONSTRAINT constraint_name ON table_name
        // The list has [table_name, constraint_name]
        if let Some(NodeEnum::List(list)) = object.node.as_ref() {
            if let [first, second] = list.items.as_slice() {
                // Emit constraint name first (second element)
                emit_node(e, second);
                e.line(LineType::SoftOrSpace);
                e.token(TokenKind::ON_KW);
                e.space();
                // Then table name (first element)
                emit_node(e, first);
            } else {
                emit_node(e, object);
            }
        } else {
            emit_node(e, object);
        }
    } else if object_type == ObjectType::ObjectRule {
        // Format: RULE rule_name ON table_name
        // The list has [table_name, rule_name]
        if let Some(NodeEnum::List(list)) = object.node.as_ref() {
            if let [first, second] = list.items.as_slice() {
                // Emit rule name first (second element)
                emit_node(e, second);
                e.line(LineType::SoftOrSpace);
                e.token(TokenKind::ON_KW);
                e.space();
                // Then table name (first element)
                emit_node(e, first);
            } else {
                emit_node(e, object);
            }
        } else {
            emit_node(e, object);
        }
    } else if object_type == ObjectType::ObjectTrigger {
        // Format: TRIGGER trigger_name ON table_name
        // The list has [table_name, trigger_name]
        if let Some(NodeEnum::List(list)) = object.node.as_ref() {
            if let [first, second] = list.items.as_slice() {
                // Emit trigger name first (second element)
                emit_node(e, second);
                e.line(LineType::SoftOrSpace);
                e.token(TokenKind::ON_KW);
                e.space();
                // Then table name (first element)
                emit_node(e, first);
            } else {
                emit_node(e, object);
            }
        } else {
            emit_node(e, object);
        }
    } else if object_type == ObjectType::ObjectPolicy {
        // Format: POLICY policy_name ON table_name
        // The list has [table_name, policy_name]
        if let Some(NodeEnum::List(list)) = object.node.as_ref() {
            if let [first, second] = list.items.as_slice() {
                // Emit policy name first (second element)
                emit_node(e, second);
                e.line(LineType::SoftOrSpace);
                e.token(TokenKind::ON_KW);
                e.space();
                // Then table name (first element)
                emit_node(e, first);
            } else {
                emit_node(e, object);
            }
        } else {
            emit_node(e, object);
        }
    } else if object_type == ObjectType::ObjectUserMapping {
        // A user mapping needs FOR before the role name
        // COMMENT ON USER MAPPING FOR role_name SERVER server_name IS 'comment'
        e.token(TokenKind::FOR_KW);
        e.space();
        emit_node(e, object);
    } else {
        // For most object types (TABLE, INDEX, SEQUENCE, VIEW, etc.), the object
        // is a List of String nodes representing a schema-qualified name that must
        // be dot-separated (e.g., public.my_table), not comma-separated.
        emit_any_name(e, object);
    }
}
