// Shell command lines in the colours of winnow-args' help: the command, its arguments, `--options` and
// `<PLACEHOLDERS>` each get a class. Replaces highlight.js's bash grammar, which knows no commands or options.
(function () {
  if (typeof hljs === "undefined") return;

  hljs.registerLanguage("bash", function () {
    const CONTINUATION = { match: /\\\n/ };
    const COMMENT = { scope: "em-comment", match: /#.*$/ };
    const VAR = { scope: "em-var", match: /\$\{[^}]*\}|\$[A-Za-z_]\w*|\$[0-9@*#?$!-]/ };
    const SUBST = { scope: "em-var", begin: /\$\(/, end: /\)/, contains: [] };
    const DOUBLE = { scope: "em-str", begin: /"/, end: /"/, contains: [{ match: /\\./ }, VAR, SUBST] };
    const SINGLE = { scope: "em-str", match: /'[^']*'/ };
    // A command runs to the end of the line or to the next `|`, `;`, `&&` or `)`; `2>&1` is not an end.
    const COMMAND = {
      begin: /[\w.\/~\[@+:][^\s|;&()`'"<>$]*/,
      beginScope: "em-cmd",
      end: /$|(?=\|\||&&|[|;)`]|&(?!\d))/,
      contains: [
        CONTINUATION,
        COMMENT,
        DOUBLE,
        SINGLE,
        SUBST,
        VAR,
        { scope: "em-opt", match: /--?[A-Za-z0-9][\w.-]*=?/ },
        { scope: "em-placeholder", match: /<[A-Za-z][\w-]*>(?:\.\.\.)?|\[[A-Z][A-Z0-9_-]*\](?:\.\.\.)?/ },
        { match: /\d*[<>]+&?\d*/ },
        { scope: "em-arg", match: /[^\s|;&()`'"<>$]+/ },
      ],
    };
    // Only where a command would start, so `em select … set` keeps `select` and `set` as arguments.
    const KEYWORD = {
      scope: "em-keyword",
      match: /\b(?:if|then|else|elif|fi|for|while|until|do|done|case|esac|function)\b(?=\s|;|$)/,
    };
    const ASSIGN = {
      begin: /[A-Za-z_]\w*\+?=/,
      beginScope: "em-var",
      end: /(?=[\s;|&)])|$/,
      contains: [DOUBLE, SINGLE, SUBST, VAR],
    };
    const PROMPT = { scope: "em-comment", match: /^\s*\$(?=\s)/ };
    const TOP = [CONTINUATION, COMMENT, PROMPT, KEYWORD, ASSIGN, DOUBLE, SINGLE, SUBST, VAR, COMMAND];
    SUBST.contains = TOP;
    return { name: "Shell command line", aliases: ["sh", "zsh", "console"], contains: TOP };
  });

  // Unlabelled blocks are usage lines and `$ em …` examples.
  hljs.configure({ languages: ["bash"] });
})();
