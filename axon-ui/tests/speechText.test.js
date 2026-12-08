import { describe, it, expect } from 'vitest'
import { plainTextForSpeech } from '../src/lib/speechText.js'

describe('plainTextForSpeech', () => {
  it('turns unpunctuated list items into separate spoken sentences', () => {
    expect(plainTextForSpeech('- An IP address in China\n- A host in the Netherlands'))
      .toBe('An IP address in China. A host in the Netherlands.')
  })

  it('adds a stop to a single list item without one', () => {
    expect(plainTextForSpeech('- An IP address in China (China Telecom Xinjiang)'))
      .toBe('An IP address in China (China Telecom Xinjiang).')
  })

  it('leaves already-punctuated items alone', () => {
    expect(plainTextForSpeech('- One.\n- Two?'))
      .toBe('One. Two?')
  })

  it('strips markdown and code blocks', () => {
    expect(plainTextForSpeech('**Bold** and `code`.')).toBe('Bold and code.')
    expect(plainTextForSpeech('Before\n```js\nlet x = 1\n```\nAfter'))
      .toBe('Before Code block omitted. After.')
  })

  it('adds a stop to prose that lacks one', () => {
    expect(plainTextForSpeech('Yes')).toBe('Yes.')
    expect(plainTextForSpeech('Already plain.')).toBe('Already plain.')
  })
})
