; Selachi: tree-sitter-ini's highlights.scm without the `@spell` co-capture (tree-sitter-highlight
; drops a node tagged with a capture it has no style for, which hid every comment).
(section_name
  (text) @type)

(comment) @comment

[
  "["
  "]"
] @punctuation.bracket

"=" @operator

(setting
  (setting_name) @property)
