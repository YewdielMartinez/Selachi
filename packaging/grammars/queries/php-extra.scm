; Selachi additions on top of tree-sitter-php's highlights.scm: declarations, attributes,
; heredoc/nowdoc delimiters and escapes that upstream leaves uncoloured.

; Class-like declarations and their parents
(class_declaration name: (name) @type)
(interface_declaration name: (name) @type)
(trait_declaration name: (name) @type)
(enum_declaration name: (name) @type)
(base_clause (name) @type)
(base_clause (qualified_name (name) @type))
(class_interface_clause (name) @type)
(class_interface_clause (qualified_name (name) @type))
(use_declaration (name) @type)
(use_declaration (qualified_name (name) @type))

; Attributes: #[Route('/x'), Deprecated]
(attribute_group "#[" @attribute)
(attribute_group "]" @attribute)
(attribute (name) @attribute)
(attribute (qualified_name (name) @attribute))

; Heredoc / nowdoc tags (<<<SQL ... SQL;) and string escapes
(heredoc_start) @label
(heredoc_end) @label
(escape_sequence) @string.escape

; Class constants and enum cases
(enum_case name: (name) @constant)
