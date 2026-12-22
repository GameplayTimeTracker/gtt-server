// What the stats page says when the chart's query fails. The server's two limits on it (ADR 0098) get their own words.
import type { ApiError } from '../api/client'
import { describeError } from '../messages'

export function describeStatsError(error: ApiError): string {
  if (error.code === 'rate_limited') {
    return 'The server is busy with other statistics. Try again in a moment.'
  }
  if (error.code === 'request.timeout') {
    return 'The server took too long to add up this range. Try again, or choose a shorter range.'
  }
  return describeError(error)
}
