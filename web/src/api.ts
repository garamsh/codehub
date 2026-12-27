// Reading `/web/api/`, which the web role forwards to the server's `/v1/` (ADR 0127).

/** A request to `/web/api/<path>` with the person's session. */
export type Api = (path: string, init?: RequestInit) => Promise<Response>;

/** An answer of the server that is not a success. */
export class ApiError extends Error {
	/** The HTTP status. */
	readonly status: number;

	constructor(status: number, detail: string) {
		super(detail);
		this.status = status;
	}
}

/** The body `path` answers, read by `parse`, or an `ApiError`. */
export async function getJson<T>(
	api: Api,
	path: string,
	parse: (body: unknown) => T,
): Promise<T> {
	const answer = await api(path, { headers: { accept: "application/json" } });
	if (!answer.ok) {
		throw await apiError(answer);
	}
	return parse(await answer.json());
}

/** The error an answer that is not a success stands for, with its problem's detail. */
export async function apiError(answer: Response): Promise<ApiError> {
	let detail = `HTTP ${answer.status}`;
	try {
		const body: unknown = await answer.json();
		if (typeof body === "object" && body !== null && "detail" in body) {
			detail = String(body.detail);
		}
	} catch {
		// A body that is no JSON leaves the status as the detail.
	}
	return new ApiError(answer.status, detail);
}
