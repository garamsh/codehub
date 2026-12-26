import { ApiError } from "./api";

/** What to say when a screen could not be read. */
export function problemText(error: unknown): string {
	if (error instanceof ApiError && error.status === 403) {
		return "볼 권한이 없습니다.";
	}
	if (error instanceof ApiError && error.status === 404) {
		return "찾는 것이 없습니다.";
	}
	return "읽지 못했습니다. 잠시 뒤 다시 열어 주세요.";
}

/** A screen that could not be read. */
export function Problem({ error }: { error: unknown }) {
	return (
		<main className="notice">
			<h1>{problemText(error)}</h1>
		</main>
	);
}
