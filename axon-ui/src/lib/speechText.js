// Turns an agent reply (markdown) into speakable prose. Shared by the chat
// read-aloud path and its tests.

// Terminal punctuation, allowing closing quotes/brackets after it.
const SENTENCE_END = /[.!?:;,…][)\]"'”’]*$/

// A markdown list item: bullet or ordered marker followed by whitespace.
const LIST_ITEM = /^[ \t]*(?:[-+*•]|\d{1,3}[.)])\s+(.*)$/

function endsSentence(s) {
  return SENTENCE_END.test(s)
}

// The agent bubble renders markdown; the utterance needs the prose only.
// List items matter most for TTS: models often write "- item" with no final
// period, and a voice reads the whole list as one run-on sentence. Each item
// gets its own stop before newlines are collapsed, so the sentence chunker can
// pause and drop its pitch between items.
export function plainTextForSpeech(md) {
  let s = String(md || '')
    .replace(/```[\s\S]*?```/g, ' Code block omitted. ')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/^#{1,6}\s+/gm, '')
    .replace(/[*_~>#`]/g, '')
  s = s
    .split(/\r?\n/)
    .map((line) => {
      const item = line.match(LIST_ITEM)
      if (!item) return line
      const text = item[1].trim()
      return text && !endsSentence(text) ? `${text}.` : text
    })
    .join(' ')
    .replace(/\s+/g, ' ')
    .trim()
  // A fragment with no sentence ending makes TTS run into the next chunk;
  // give it a full stop (streamed sentences are synthesized one at a time).
  if (s && !endsSentence(s)) s += '.'
  return s
}
