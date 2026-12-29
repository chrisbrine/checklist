/* Which take the owner looks at, by numbers alone: where the pictures of the takes stand, and which part of the window shows them. sight.js uses it. */

/** With so much of its pictures in view a take is whole. A nudge of the wheel hides nothing that matters. */
const whole = .9;
/** Nobody sees that a take shows so little less than another. Else a tiny scroll at half and half would change them, and the loop would begin again. */
const even = .02;
/** Another whole take has to be nearer to the line by so much of the window. Else two of them would take turns. */
const lead = .08;
/** With less of its pictures in view a take is not on the screen. */
export const least = 1 / 3;

/** How much of a take is in view, up to 1. One that is taller than the window is whole when it fills it. */
export function shareOf({top, bottom}, view) {
  const seen = Math.min(bottom, view.bottom) - Math.max(top, view.top), room = Math.min(bottom - top, view.bottom - view.top);
  return room > 0 ? Math.min(1, Math.max(0, seen) / room / whole) : 0;
}

/** The height at which the owner looks: the middle of the window, and near both ends of the page the end itself. So the first and the last take have their turn
 * although they never reach the middle. */
export function lineOf({scrollTop, scrollHeight, clientHeight}, view) {
  const height = view.bottom - view.top, after = Math.max(0, scrollHeight - clientHeight - scrollTop), total = scrollTop + after;
  if (!total) return view.top + height / 2;
  if (total <= height) return view.top + height * scrollTop / total;
  return view.top + Math.min(scrollTop, height / 2) + height / 2 - Math.min(after, height / 2);
}

/** The take that the owner looks at after a scroll, of `takes` with the place of their pictures: the one that shows the most of itself now. What was before the
 * scroll counts only among takes that show as much, and among whole ones. There an own choice stays, and a take that a scroll chose stays while no other is clearly nearer to the line. */
export function lookedAt(takes, view, line, current, isChosen = false) {
  const seen = takes.map(take => ({...take, share: shareOf(take, view), way: Math.abs((take.top + take.bottom) / 2 - line)})).filter(({share}) => share > 0);
  const own = seen.find(({item}) => item === current), aside = take => (own ? Math.abs(take.left - own.left) : take.left);
  const [best] = seen.sort((a, b) => b.share - a.share || a.way - b.way || aside(a) - aside(b));
  if (!own || own.share < best.share - even) return best?.item ?? null;
  return best.share < 1 || isChosen || own.way <= best.way + (view.bottom - view.top) * lead ? own.item : best.item;
}
