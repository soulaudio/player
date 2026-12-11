/// <reference types="vite/client" />
// Architecture gate: no user-facing string may be hardcoded in a component.
// Every label, heading, button, placeholder, and accessible name must come
// from the i18n catalogs via `t()`/`translate()` so the whole UI localizes
// 1:1 with the desktop player (en/de/es/zh/cs). This test parses every
// `src/**/*.tsx` with the TypeScript compiler and fails on any literal text
// that reaches the DOM without going through the translator.
//
// What counts as a violation:
//   - JSX text with a letter (`<p>Save</p>`)
//   - a text-bearing JSX attribute whose value is a string literal
//     (placeholder, title, alt, label, aria-label)
//   - a string/template literal rendered directly as JSX child content
//     (`{"Saving..."}`, `{cond ? "A" : "B"}`)
// Strings with no letters (decorative placeholders like "............",
// class names, element ids, wire tokens in non-text attributes) are allowed.
import * as ts from "typescript";
import { expect, it } from "vitest";

// Vite reads every component's source as raw text at test time, so the sweep
// needs no filesystem access. Test files are excluded from the gate.
const SOURCES = import.meta.glob("/src/**/*.tsx", {
  eager: true,
  query: "?raw",
  import: "default",
}) as Record<string, string>;

// JSX attributes whose value is shown to the user or read by assistive tech.
const TEXT_ATTRS = new Set(["placeholder", "title", "alt", "label", "aria-label"]);

function hasLetter(text: string): boolean {
  return /\p{L}/u.test(text);
}

interface Violation {
  file: string;
  line: number;
  text: string;
}

// A string/template literal rendered as JSX child content, reached through the
// idioms that carry inline text: a bare literal, a parenthesized one, the arms
// of a ternary, or the right side of `&&`/`||`. Deliberately does NOT descend
// into nested JSX elements (their text/attributes are visited on their own).
function literalChildText(expr: ts.Expression): string | null {
  if (ts.isParenthesizedExpression(expr)) {
    return literalChildText(expr.expression);
  }
  if (ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) {
    return expr.text;
  }
  if (ts.isTemplateExpression(expr)) {
    // Only the STATIC text parts are user-facing copy; the `${...}`
    // interpolations are values (variable refs, t() calls, numbers). Check the
    // literal spans alone, so a separator template like `` ` · ${year}` `` is
    // allowed while `` `index v${n}` `` (real copy) is still flagged.
    return (
      expr.head.text + expr.templateSpans.map((span) => span.literal.text).join("")
    );
  }
  if (ts.isConditionalExpression(expr)) {
    return literalChildText(expr.whenTrue) ?? literalChildText(expr.whenFalse);
  }
  if (
    ts.isBinaryExpression(expr) &&
    (expr.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken ||
      expr.operatorToken.kind === ts.SyntaxKind.BarBarToken)
  ) {
    return literalChildText(expr.right) ?? literalChildText(expr.left);
  }
  return null;
}

function scan(file: string, content: string): Violation[] {
  const source = ts.createSourceFile(
    file,
    content,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  const violations: Violation[] = [];
  const record = (node: ts.Node, text: string) => {
    const { line } = source.getLineAndCharacterOfPosition(node.getStart(source));
    violations.push({ file, line: line + 1, text: text.trim() });
  };

  const visit = (node: ts.Node) => {
    if (ts.isJsxText(node)) {
      if (hasLetter(node.text)) {
        record(node, node.text);
      }
    } else if (ts.isJsxAttribute(node)) {
      const name = node.name.getText(source);
      if (
        TEXT_ATTRS.has(name) &&
        node.initializer &&
        ts.isStringLiteral(node.initializer) &&
        hasLetter(node.initializer.text)
      ) {
        record(node, `${name}="${node.initializer.text}"`);
      }
    } else if (
      ts.isJsxExpression(node) &&
      node.expression &&
      (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent))
    ) {
      const text = literalChildText(node.expression);
      if (text !== null && hasLetter(text)) {
        record(node, text);
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return violations;
}

it("has no hardcoded user-facing strings in any component", () => {
  const files = Object.keys(SOURCES).filter(
    (path) => !path.endsWith(".test.tsx"),
  );
  // Sanity check that the sweep actually found the component tree.
  expect(files.length).toBeGreaterThan(5);

  const violations = files.flatMap((file) => scan(file, SOURCES[file]));

  if (violations.length > 0) {
    const report = violations
      .map((v) => `  ${v.file}:${v.line}  ${JSON.stringify(v.text)}`)
      .join("\n");
    throw new Error(
      `Hardcoded user-facing strings found. Route each through t()/translate() ` +
        `and add a key to src/i18n/locales/*.ts:\n${report}`,
    );
  }
  expect(violations).toHaveLength(0);
});
