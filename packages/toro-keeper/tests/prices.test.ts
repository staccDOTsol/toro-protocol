import { describe, expect, test } from 'bun:test'
import { parseMarketPrices } from '../src/prices.js'

describe('prices from the site', () => {
  test('read where the site puts them, older place as well', () => {
    expect(parseMarketPrices({ prices: { solUsd: 60.9, navSol: 3.32 } })).toEqual({ solUsd: 60.9, navSol: 3.32 })
    expect(parseMarketPrices({ solUsd: 60.9 })).toEqual({ solUsd: 60.9, navSol: undefined })
  })
  test('anything that cannot be a price is not one', () => {
    for (const body of [null, 'x', {}, { prices: { solUsd: '60', navSol: 0 } }, { prices: { solUsd: NaN, navSol: 1e9 } }]) {
      expect(parseMarketPrices(body)).toEqual({ solUsd: undefined, navSol: undefined })
    }
  })
})
