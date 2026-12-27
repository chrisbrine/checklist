/** Inspector state: closed, a single item, or two items side by side. Pure, so it is testable without a DOM. */
export class InspectorModel {
  items = [];
  mode = "closed";
  left = 0;
  right = 0;
  textMode = "styled";

  get comparable() { return this.items.length > 1; }
  get current() { return this.items[this.left] ?? null; }

  open(items, index, mode = "single") {
    if (!Array.isArray(items) || !items.length || !items.every(item => item?.kind && item.src)) {
      throw new Error("Only inline media can open in the inspector");
    }
    this.items = items;
    this.left = Number.isInteger(index) && index >= 0 && index < items.length ? index : 0;
    this.right = (this.left + 1) % items.length;
    this.mode = "single";
    this.textMode = "styled";
    if (mode === "compare") this.compare();
  }

  compare() {
    if (this.mode !== "closed" && this.comparable) this.mode = "compare";
  }

  single() {
    if (this.mode !== "closed") this.mode = "single";
  }

  setTextMode(next) {
    if (this.mode !== "closed" && (next === "styled" || next === "raw")) this.textMode = next;
  }

  step(delta) {
    if (this.mode === "closed") return;
    const count = this.items.length;
    this.left = (((this.left + delta) % count) + count) % count;
  }

  pick(side, index) {
    if (this.mode === "closed" || !["left", "right"].includes(side)) return;
    if (Number.isInteger(index) && index >= 0 && index < this.items.length) this[side] = index;
  }

  close() {
    this.items = [];
    this.mode = "closed";
    this.left = 0;
    this.right = 0;
    this.textMode = "styled";
  }
}
