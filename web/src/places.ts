// The places the two search boxes find: the repositories of an organisation and the files of
// a repository.

import type { Api } from "./api";
import { filePaths, refs, repositories } from "./data";
import { fileHref, repoHref } from "./route";
import type { Found } from "./search";

/** The repositories of an organisation. */
export async function repoPlaces(api: Api, org: string): Promise<Found[]> {
	return (await repositories(api, org)).map((repo) => ({
		label: repo.name,
		href: repoHref(org, repo.name),
		icon: "repo" as const,
	}));
}

/** The files of a repository at `at`, or at `main`. */
export async function filePlaces(
	api: Api,
	org: string,
	repo: string,
	at: string | null,
): Promise<Found[]> {
	const id =
		at ??
		(await refs(api, org, repo)).find((ref) => ref.name === "main")?.changeset;
	if (!id) {
		return [];
	}
	return (await filePaths(api, org, repo, id)).map((path) => ({
		label: path,
		href: fileHref(org, repo, path, at),
		icon: "file" as const,
	}));
}
