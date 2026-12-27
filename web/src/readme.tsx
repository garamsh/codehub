import { contentUrl, README_LIMIT, readText } from "./content";
import { Icon } from "./icons";
import { Markdown } from "./markdown";
import { fileHref } from "./route";
import type { Fetch } from "./session";
import { useLoad } from "./use-load";

/** The README of a folder, drawn from its Markdown. */
export function Readme({
	fetch,
	org,
	repo,
	folder,
	name,
	at,
}: {
	fetch: Fetch;
	org: string;
	repo: string;
	folder: string;
	name: string;
	at: string;
}) {
	const path = folder ? `${folder}/${name}` : name;
	const url = contentUrl(org, repo, path, at);
	const content = useLoad(`readme:${url}`, () =>
		readText(fetch, url, README_LIMIT),
	);
	if (content.kind !== "ready" || content.value.kind === "failed") {
		return null;
	}
	return (
		<section className="box readme" aria-label="README">
			<div className="bar">
				<Icon name="book" size={16} />
				<b>README</b>
			</div>
			<div className="markdown">
				{content.value.kind === "text" ? (
					<Markdown
						text={content.value.text}
						source={{ org, repo, folder, at }}
					/>
				) : (
					<a href={fileHref(org, repo, path, at)}>{name}</a>
				)}
			</div>
		</section>
	);
}
