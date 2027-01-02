/**
 * A ref for something that opens in place, such as a form in a list: focus
 * moves to it when it appears, and back to where it was when it goes away,
 * unless focus has moved on.
 */
export function takeFocus(node: HTMLElement | null) {
  if (!node) return undefined;
  const before = document.activeElement;
  node.focus();
  return () => {
    // After the update that removes it, when what opened it can take focus.
    requestAnimationFrame(() => {
      if (document.activeElement === document.body && before instanceof HTMLElement) {
        before.focus();
      }
    });
  };
}
