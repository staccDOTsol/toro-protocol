export interface MarketPrices {
  /** Price of SOL in USD. */
  solUsd?: number
  /** Price of toroSOL in SOL. */
  navSol?: number
}

export const MARKET_STATE_URL = 'https://torosol.fun/api/state'

/** Takes only numbers that can be a price; anything else counts as not known. */
export function parseMarketPrices(body: unknown): MarketPrices {
  const state = (body ?? {}) as { solUsd?: unknown; navSol?: unknown; prices?: { solUsd?: unknown; navSol?: unknown } }
  const within = (value: unknown, low: number, high: number) =>
    typeof value === 'number' && value > low && value < high ? value : undefined
  return {
    solUsd: within(state.prices?.solUsd ?? state.solUsd, 1, 100_000),
    navSol: within(state.prices?.navSol ?? state.navSol, 0.5, 1_000),
  }
}

/** The site takes up to ten seconds when its cache is cold. Never throws: without an answer the caller keeps what it had. */
export async function fetchMarketPrices(timeoutMs = 20_000): Promise<MarketPrices> {
  try {
    const response = await fetch(MARKET_STATE_URL, { signal: AbortSignal.timeout(timeoutMs) })
    return response.ok ? parseMarketPrices(await response.json()) : {}
  } catch {
    return {}
  }
}
