import { layout, layoutOptions, run, setShared, shared, window } from "herdr";

export const SIDEBAR = { id: "sidebar" };
export const expanded = width => typeof width === "number" && width >= 160;
// A layout with pages in its sidebar says so in the props of the sidebar's top block.
export const pagesLook = root => findNode(root, "sidebar-top")?.content?.props?.look === "pages";
export const defaultWidth = (root = layout()) => pagesLook(root) ? 252 : 268;
export const railWidth = (root = layout()) => window()?.platform === "macos" ? 76 : pagesLook(root) ? 54 : 44;
export const sidebarMode = () => layoutOptions().sidebar_button === "hide" ? "hide" : "rail";
export const sidebarWidthKey = (name = shared("layout")) => JSON.stringify(["sidebar.width", name]);
// Whether the person folded the sidebar, once they chose.
export const sidebarChoiceKey = (name = shared("layout")) => JSON.stringify(["sidebar.folded", name]);
// Whether the window's width folded the sidebar, so that a wider one unfolds it.
export const windowFoldKey = (name = shared("layout")) => JSON.stringify(["sidebar.folded_by_window", name]);
export const resizeSidebar = px => run("layout.resize", { ...SIDEBAR, px });
// A layout may give the sheet a margin to take a hidden sidebar's place.
// Both changes go out together: one resize for the terminals, not two.
const MARGIN = { id: "sheet-left-margin" };
const margin = command => { if (findNode(layout(), MARGIN.id)) run(command, MARGIN); };
export const hideSidebar = () => { run("layout.hide", SIDEBAR); margin("layout.show"); };
export const showSidebar = () => { run("layout.show", SIDEBAR); margin("layout.hide"); };

export function rememberWidth(root, sidebar) {
  if (!sidebar || (!sidebar.hidden && expanded(sidebar.size?.px))) return;
  const key = sidebarWidthKey();
  if (expanded(shared(key))) return;
  const source = root?.cloned_from?.name;
  const inherited = [
    sidebar.size?.px,
    source ? shared(sidebarWidthKey(source)) : null,
    shared("sidebar.width"),
  ].find(expanded);
  if (inherited !== undefined) setShared(key, inherited);
}

export function findNode(node, id) {
  if (node?.id === id) return node;
  for (const child of node?.children ?? []) {
    const found = findNode(child, id);
    if (found) return found;
  }
  return null;
}

const folded = sidebar => sidebar.hidden || !expanded(sidebar.size?.px ?? defaultWidth());

export function unfoldSidebar(root, sidebar) {
  const width = sidebar.size?.px ?? defaultWidth(root);
  rememberWidth(root, sidebar);
  const remembered = shared(sidebarWidthKey());
  resizeSidebar(expanded(width) ? width : expanded(remembered) ? remembered : defaultWidth(root));
  if (sidebar.hidden) showSidebar();
}

export function foldSidebar(root, sidebar) {
  setShared(sidebarWidthKey(), sidebar.size?.px ?? defaultWidth(root));
  if (sidebarMode() === "hide") hideSidebar();
  else resizeSidebar(railWidth(root));
}

export function toggleSidebar() {
  const root = layout();
  const sidebar = findNode(root, SIDEBAR.id);
  if (!sidebar) return;
  const unfold = folded(sidebar);
  setShared(sidebarChoiceKey(), !unfold);
  (unfold ? unfoldSidebar : foldSidebar)(root, sidebar);
}

// A window narrower than this folds the sidebar of a layout with pages.
export const FOLD_UNDER = 1100;
