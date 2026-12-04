; Selachi: decorators (@Injectable(), @Input() name, @app.route) as attributes. Listed LAST in
; plugins.json: for two patterns on the same node the later one wins in tree-sitter-highlight.
(decorator "@" @attribute)
(decorator (identifier) @attribute)
(decorator (call_expression function: (identifier) @attribute))
(decorator (member_expression property: (property_identifier) @attribute))
(decorator (call_expression function: (member_expression property: (property_identifier) @attribute)))

; Destructured bindings: `function f({ a, b }: Props)`, `const { x } = y`.
(shorthand_property_identifier_pattern) @variable
