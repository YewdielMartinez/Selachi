; Selachi: heredoc / nowdoc injections for tree-sitter-php.
;
; Upstream uses `(heredoc_end) @injection.language`, but the end tag comes AFTER the body in the
; document and tree-sitter-highlight acts on a match at its first capture, before the language
; capture exists, so nothing was ever injected. Here the language is fixed per tag with a
; predicate instead (<<<SQL ... SQL; <<<'HTML' ...). `injection.include-children` is needed
; because the body is made of string_content / interpolation children.
((comment) @injection.content
  (#set! injection.language "phpdoc"))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(sql|mysql|pgsql|postgresql))$")
  (#set! injection.language "sql")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(sql|mysql|pgsql|postgresql))$")
  (#set! injection.language "sql")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(html|htm))$")
  (#set! injection.language "html")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(html|htm))$")
  (#set! injection.language "html")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(css))$")
  (#set! injection.language "css")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(css))$")
  (#set! injection.language "css")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(js|javascript))$")
  (#set! injection.language "javascript")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(js|javascript))$")
  (#set! injection.language "javascript")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(json))$")
  (#set! injection.language "json")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(json))$")
  (#set! injection.language "json")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(bash|sh|shell))$")
  (#set! injection.language "bash")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(bash|sh|shell))$")
  (#set! injection.language "bash")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(yaml|yml))$")
  (#set! injection.language "yaml")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(yaml|yml))$")
  (#set! injection.language "yaml")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(python|py))$")
  (#set! injection.language "python")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(python|py))$")
  (#set! injection.language "python")
  (#set! injection.include-children))

(heredoc
  value: (heredoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(md|markdown))$")
  (#set! injection.language "markdown")
  (#set! injection.include-children))

(nowdoc
  value: (nowdoc_body) @injection.content
  end_tag: (heredoc_end) @_end
  (#match? @_end "^(?i:(md|markdown))$")
  (#set! injection.language "markdown")
  (#set! injection.include-children))

((text) @injection.content
 (#set! injection.language "html")
 (#set! injection.combined))
