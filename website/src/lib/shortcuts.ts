import source from "../../../docs/kade/shortcuts.md?raw";

export interface Shortcut { action: string; own: boolean; keys: string }
export interface Group { title: string; shortcuts: Shortcut[] }

const escape = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;");

export const groups: Group[] = source.split(/^## /m).slice(1).map((section) => {
  const [title, ...lines] = section.split("\n");
  const shortcuts = lines
    .filter((line) => line.startsWith("|") && !line.startsWith("|---") && !line.startsWith("| Action"))
    .map((line) => {
      const [action, keys] = line.split(" | ").map((cell) => cell.replace(/^\| | \|$/g, "").trim());
      return {
        action: action.replace(/\*\*/g, ""),
        own: action.startsWith("**"),
        keys: escape(keys).replace(/``\s?(.+?)\s?``|`(.+?)`/g, (_, a, b) => `<kbd>${a ?? b}</kbd>`),
      };
    });
  return { title, shortcuts };
});
