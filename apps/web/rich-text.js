/* CL-864 T3 shell: closed Markdown and stored rich-block parser. */
export function parseRichText(text) { return {blocks: [], raw: String(text ?? "")}; }
