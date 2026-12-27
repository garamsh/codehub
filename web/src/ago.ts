/** How long before `now` the time `at` was, both in seconds since the epoch, in the screens'
 * words. */
export function ago(at: number, now: number): string {
	const seconds = Math.max(0, now - at);
	if (seconds < 60) {
		return "방금";
	}
	if (seconds < 3600) {
		return `${Math.floor(seconds / 60)}분 전`;
	}
	if (seconds < 86_400) {
		return `${Math.floor(seconds / 3600)}시간 전`;
	}
	if (seconds < 2 * 86_400) {
		return "어제";
	}
	if (seconds < 30 * 86_400) {
		return `${Math.floor(seconds / 86_400)}일 전`;
	}
	const day = new Date(at * 1000);
	return `${day.getFullYear()}. ${day.getMonth() + 1}. ${day.getDate()}.`;
}
