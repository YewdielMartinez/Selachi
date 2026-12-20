; Selachi: injections for tree-sitter-astro-next.
;
; Same as upstream, except that `{expressions}` (in text and in attributes) are injected one
; by one instead of `injection.combined`: combined would parse every expression of the file
; as a single TypeScript document (`title count + 1 ...`), which is never valid code.

; Frontmatter (between the `---` fences) -> TypeScript
(frontmatter
  (frontmatter_js_block) @injection.content
  (#set! injection.language "typescript")
  (#set! injection.combined))

; <script> -> TypeScript
(script_element
  (raw_text) @injection.content
  (#set! injection.language "typescript"))

; <style> -> CSS
(style_element
  (raw_text) @injection.content
  (#set! injection.language "css"))

; attr={expr} -> TypeScript
(attribute_interpolation
  (attribute_js_expr) @injection.content
  (#set! injection.language "typescript"))

; {expr} in markup -> TypeScript
(html_interpolation
  (permissible_text) @injection.content
  (#set! injection.language "typescript"))
