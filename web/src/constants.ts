export const INSTRUMENTS = ["AAPL.US", "SPY.US", "BTC-USD.X", "ETH-USD.X"] as const;
export type InstrumentId = (typeof INSTRUMENTS)[number];
