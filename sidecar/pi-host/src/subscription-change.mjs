// Subscription-change notification forwarding (S3a substrate wire).
// parity: learnharness/src/agent/subscription-connections.ts:20-23 —
// `onSubscriptionChange` composes both bridges' listeners into one
// no-argument callback. The TS listener (jobs.ts:656-671) is invoked
// synchronously by the bridges with no debounce, so the forwarder
// calls `notify` synchronously on every bridge change. Which bridge
// fired carries no information the host needs (TS listeners re-read
// per-provider state), so the notification payload is empty.
export function wireSubscriptionChanges(bridges, notify) {
	const stops = bridges.map((bridge) => bridge.onChange(() => notify()));
	return () => {
		for (const stop of stops) stop();
	};
}
