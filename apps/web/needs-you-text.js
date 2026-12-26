/* Texts of agents as the Needs You page shows them. A text can hold marks that nobody sees and that turn the letters after them around, so that a reader takes one text for
 * another. The strip of the Mac app leaves the same marks out. Letters that run from right to left by themselves stay as they are. */

const turns = /\p{Bidi_Control}/gu;
/** What a command could hold without being seen. The end of a line and a tab can be seen. */
const unseen = /[\p{Bidi_Control}\p{Default_Ignorable_Code_Point}]|(?![\n\t])\p{Cc}/gu;
/** These name something to the service, or prove it. They are never shown, and have to go back exactly as they came. */
const exact = /(^|_)(ids?|identity|sha256|cursor)$/;

export const plain = text => String(text ?? "").replace(turns, "");

/** Every text of a reply without such marks. A command keeps them until it is drawn, because the page says when it left something out. */
export function cleaned(value, name = "") {
  if (typeof value === "string") return exact.test(name) ? value : plain(value);
  if (Array.isArray(value)) return value.map(one => cleaned(one, name));
  if (typeof value !== "object" || value === null) return value;
  const parts = Object.fromEntries(Object.entries(value).map(([key, part]) => [key, cleaned(part, key)]));
  return name === "command" ? {...parts, text: value.text} : parts;
}

/** The command as it stands on the page. Exactly this text is copied. */
export function commandWords({text}) {
  const shown = String(text ?? "").replace(/\r\n/g, "\n").replace(unseen, "");
  return {shown, isShortened: shown !== text};
}
