import { createHighlighterCore, type ThemedToken } from "shiki/core";
import { createJavaScriptRegexEngine } from "shiki/engine/javascript";
import type { ExampleLanguage } from "./local-api-example";

const grammars = { curl: "shellscript", javascript: "javascript", python: "python" } as const satisfies Record<ExampleLanguage, string>;

/**
 * Tokenizes the Local API examples with GitHub's light high-contrast and dark
 * default themes, whose every token color keeps 4.5:1 on the examples'
 * muted surface (WCAG 1.4.3); GitHub Light's keywords and comments don't. The
 * JavaScript regex engine avoids WebAssembly, which the app's CSP does not
 * allow. Tokens carry both colors as `--shiki-light` and `--shiki-dark`.
 */
export async function createExampleHighlighter(): Promise<(code: string, language: ExampleLanguage) => ThemedToken[][]> {
  const highlighter = await createHighlighterCore({
    themes: [import("shiki/themes/github-light-high-contrast.mjs"), import("shiki/themes/github-dark-default.mjs")],
    langs: [import("shiki/langs/javascript.mjs"), import("shiki/langs/python.mjs"), import("shiki/langs/shellscript.mjs")],
    engine: createJavaScriptRegexEngine(),
  });
  return (code, language) => highlighter.codeToTokens(code, {
    lang: grammars[language],
    themes: { light: "github-light-high-contrast", dark: "github-dark-default" },
    defaultColor: false,
  }).tokens;
}
