import js from "@eslint/js";
import tsParser from "@typescript-eslint/parser";
import tsPlugin from "@typescript-eslint/eslint-plugin";
import reactHooks from "eslint-plugin-react-hooks";
import reactRefresh from "eslint-plugin-react-refresh";

const ROUTES = {
  folder: "routes",
  message:
    "A page is built from this layer, never the other way: move what both need out of routes.",
};
const BLOCKS = {
  folder: "blocks",
  message: "Blocks are built from hooks and lib, never the other way: move what both need there.",
};

const mayNotImport = (files, layers) => ({
  files,
  // A test beside a hook or a block may draw the page that uses it.
  ignores: ["**/*.test.{ts,tsx}"],
  rules: {
    "no-restricted-imports": [
      "error",
      {
        patterns: layers.map(({ folder, message }) => ({ group: [`**/${folder}/**`], message })),
      },
    ],
    // no-restricted-imports does not read `import()`, which loads the parts of the app.
    "no-restricted-syntax": [
      "error",
      ...layers.map(({ folder, message }) => ({
        selector: `ImportExpression[source.value=/\\u002F${folder}\\u002F/]`,
        message,
      })),
    ],
  },
});

export default [
  {
    ignores: ["dist", "node_modules"],
  },
  js.configs.recommended,
  {
    files: ["**/*.{ts,tsx}"],
    languageOptions: {
      parser: tsParser,
      parserOptions: {
        ecmaVersion: 2022,
        sourceType: "module",
        ecmaFeatures: { jsx: true },
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
    plugins: {
      "@typescript-eslint": tsPlugin,
      "react-hooks": reactHooks,
      "react-refresh": reactRefresh,
    },
    rules: {
      ...tsPlugin.configs["strict-type-checked"].rules,
      ...reactHooks.configs.recommended.rules,
      "react-refresh/only-export-components": ["warn", { allowConstantExport: true }],
      // TypeScript resolves identifiers itself; core no-undef misfires on
      // type-only references (DOM lib types, React) and global APIs.
      "no-undef": "off",
      "@typescript-eslint/no-unused-vars": [
        "error",
        { argsIgnorePattern: "^_", varsIgnorePattern: "^_" },
      ],
      "@typescript-eslint/consistent-type-assertions": ["error", { assertionStyle: "never" }],
      "@typescript-eslint/consistent-type-imports": [
        "error",
        { fixStyle: "separate-type-imports" },
      ],
      "@typescript-eslint/switch-exhaustiveness-check": "error",
      // `onClick={() => setOpen(true)}` returns nothing anyone reads.
      "@typescript-eslint/no-confusing-void-expression": ["error", { ignoreArrowShorthand: true }],
      // The strict set's own options, but for numbers.
      "@typescript-eslint/restrict-template-expressions": [
        "error",
        {
          allowAny: false,
          allowBoolean: false,
          allowNever: false,
          allowNullish: false,
          allowNumber: true,
          allowRegExp: false,
        },
      ],
      eqeqeq: ["error", "always", { null: "ignore" }],
      "no-console": ["error", { allow: ["warn", "error"] }],
      "no-var": "error",
      "prefer-const": "error",
      "prefer-rest-params": "error",
      "prefer-spread": "error",
    },
  },
  {
    files: ["**/*.test.{ts,tsx}", "src/test/**"],
    rules: {
      // A test states what it knows of its own fixture; what it gets wrong fails the test.
      "@typescript-eslint/consistent-type-assertions": "off",
      "@typescript-eslint/no-non-null-assertion": "off",
      // A stand-in for `navigator` or `location` copies what it does not replace.
      "@typescript-eslint/no-misused-spread": "off",
      // A stub is async because what it stands for is.
      "@typescript-eslint/require-await": "off",
    },
  },
  {
    // shadcn primitives: the CLI wrote them, and most were changed by hand since (their
    // `[kit-shadcn]` comments say how), so running it again would undo those changes. The
    // rules are off for the code it wrote: helpers exported beside components
    // (`buttonVariants`, `useFormField`), type assertions, checks the types make unneeded.
    files: ["src/components/ui/**"],
    rules: {
      "react-refresh/only-export-components": "off",
      "@typescript-eslint/consistent-type-assertions": "off",
      "@typescript-eslint/no-unnecessary-condition": "off",
      "@typescript-eslint/no-unnecessary-template-expression": "off",
      "@typescript-eslint/no-unnecessary-type-conversion": "off",
      // Radix declares its callback props as methods; none reads `this`.
      "@typescript-eslint/unbound-method": "off",
    },
  },
  mayNotImport(["src/components/**", "src/store/**"], [ROUTES]),
  mayNotImport(["src/lib/**", "src/hooks/**"], [ROUTES, BLOCKS]),
  {
    files: ["**/*.{ts,tsx}"],
    ignores: ["src/lib/status/**"],
    rules: {
      // The plugin's own rule: a second no-restricted-imports would replace the layers' one.
      "@typescript-eslint/no-restricted-imports": [
        "error",
        {
          patterns: [
            {
              group: ["**/status/chip"],
              importNames: ["chip"],
              message:
                "Only the files of lib/status build a status: add its mapper or its fixed chip there.",
            },
          ],
        },
      ],
    },
  },
];
