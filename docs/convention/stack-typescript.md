# TypeScript — Web App Conventions

> How the browser app in `web/` is laid out and checked: toolchain, packages, types,
> comments, tests, commands.
>
> Checked against Node 26.15.1, npm 11, TypeScript 7.1.2, Vite 8.4.6, Vitest 5.1.2,
> Biome 2.6.12 and Playwright 1.66.1. A claim below that names no version holds for these.

## Toolchain and packages

- `web/.node-version` names the Node line, a major release that is the current LTS; CI's setup and the server image's web stage read it, and the image's base is a release of that line, pinned by digest.
- npm installs the packages, `npm ci` from the committed `web/package-lock.json`. `web/package.json` names every package at an exact version, never a range, so the manifest and the lockfile say the same.
- A package is added only where the app or its checks cannot do without it. A package's typings (`@types/*`) are added with the package they type.
- Dependabot's `npm` entry for `/web` moves the versions; the PM merges its pull requests.

## Layout

- `web/index.html` is Vite's entry; `web/src/main.tsx` mounts the app and is the one module that reads browser globals (`fetch`, `location`, `navigator`). Every other module takes them as parameters, so a test passes substitutes.
- A file holds one component or one concern, named in kebab-case (`top-bar.tsx`); a component is exported by its PascalCase name.
- Design values copied from another repository live under `web/src/design/` with the repository, path and full commit they came from.
- The built app is `web/dist/`; nothing under it is committed.

## Types and trust boundaries

- `tsconfig.json` is `strict`, with `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes` and `verbatimModuleSyntax`; `tsc --noEmit` checks every file under `src` and `e2e` and the two configuration files.
- JSON from the server is `unknown` until a function checks its shape and returns a typed value or throws naming what is missing. No `as` cast of a response body to its type.

## Addresses

- A screen's content is named by its address: another file, folder, changeset (`?at=`), view (`?view=`), tab, settings panel or page of a list gets an address and a history entry, and Back, reload and a shared link show the same screen.
- A selected line, a sort, a filter and a search term are kept in the address with `replaceState`, adding no entry. A dialog, a menu, an open folder of a tree, a notice and a form being written leave the address as it is.
- Whatever moves to another screen is an `<a href>`; `navigation.ts` moves within the app without loading the page.
- A screen opened again draws what it last read from memory (`useLoad`) and reads it anew. A 401, 403 or 404 and signing out drop it; none of it goes to browser storage.
- Back restores the scroll position, and each screen sets its own `document.title`.

## Comments and docs

- `/** ... */` above every exported function, type and component; `//` inside a body.

## Format and lint

- Biome formats and lints, with its defaults and its `recommended` rules; `web/biome.json` holds nothing else. A rule is turned off only in the file and for the line it does not fit, with the reason beside it.
- CSS is plain CSS files imported by the module that uses them, reading the design values as custom properties.

## Testing

- **Unit**: Vitest in Node, files `*.test.ts` or `*.test.tsx` beside the module they test under `web/src`. A component is rendered with `react-dom/server`'s `renderToStaticMarkup` and asserted on its markup; behaviour that needs events is a browser test.
- **E2E**: Playwright with Chromium, files `*.spec.ts` under `web/e2e` that sign in at Dex and take the built server's answers, run by a test of the repository's `e2e` package that starts that server against the check services and runs `npm run e2e` (`e2e/tests/web.rs`).
- **Integration**: the `web/e2e` file that answers `/web/api/` and `/web/content/` with test data (`screens.spec.ts`) is an integration test, run by the same command.
- A test reads a setting from the environment through one function that fails naming the variable and the command that sets it.

## Verification commands

- `make web`: `npm ci`, `biome ci .`, `tsc --noEmit`, `vitest run`, `vite build`, in `web/`.
- `make e2e-web`: installs Playwright's Chromium and runs the browser tests through `e2e/tests/web.rs`.
