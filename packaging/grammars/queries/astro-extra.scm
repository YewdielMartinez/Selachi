; Selachi: extra captures for tree-sitter-astro-next, appended AFTER upstream's
; highlights (the later pattern wins when two match the same node).
;
; Capitalised tags are Astro / framework components (<Layout>, <Card />): colour them as
; types so they stand apart from plain HTML elements.
((tag_name) @type
  (#match? @type "^[A-Z]"))

; `client:load`, `set:html`, `is:inline`... are Astro directives.
((attribute_name) @keyword
  (#match? @keyword "^(client|server|set|is|transition|define):"))

; The `---` fences around the frontmatter.
(frontmatter "---" @punctuation.delimiter)
