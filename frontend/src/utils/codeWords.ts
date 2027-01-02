/** `snake_case` as a sentence: the words for a code this build does not know. */
export function codeWords(code: string): string {
  const words = code.replace(/_/g, ' ').trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : code;
}
