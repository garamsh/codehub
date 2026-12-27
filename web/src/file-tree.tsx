import { useState } from "react";

import type { Api } from "./api";
import { type Entry, folder } from "./data";
import { Icon } from "./icons";
import { filePlaces } from "./places";
import { fileHref } from "./route";
import { Search } from "./search";
import { useLoad } from "./use-load";

/** Where a tree reads and what it marks. */
interface Tree {
	api: Api;
	org: string;
	repo: string;
	id: string;
	at: string | null;
	/** The file shown, whose folders start open. */
	current: string;
}

/** The repository's folders and files beside a file, with a box that finds one. */
export function FileTree(tree: Tree) {
	const { api, org, repo, at } = tree;
	return (
		<nav className="tree" aria-label="파일" data-scroll>
			<Search
				className="find tree-find"
				placeholder="파일 찾기"
				load={() => filePlaces(api, org, repo, at)}
			/>
			<Folder tree={tree} path="" level={0} />
		</nav>
	);
}

/** The names of one folder of the tree, read when the folder is first opened. */
function Folder({
	tree,
	path,
	level,
}: {
	tree: Tree;
	path: string;
	level: number;
}) {
	const loaded = useLoad(
		`tree:${tree.org}/${tree.repo}@${tree.id}/${path}`,
		() => folder(tree.api, tree.org, tree.repo, tree.id, path),
	);
	if (loaded.kind !== "ready") {
		return null;
	}
	return (
		<ul>
			{loaded.value.map((entry) => (
				<Row
					key={entry.name}
					tree={tree}
					entry={entry}
					path={path ? `${path}/${entry.name}` : entry.name}
					level={level}
				/>
			))}
		</ul>
	);
}

/** One name of the tree: a folder that opens in place, or a link to a file. */
function Row({
	tree,
	entry,
	path,
	level,
}: {
	tree: Tree;
	entry: Entry;
	path: string;
	level: number;
}) {
	const [open, setOpen] = useState(tree.current.startsWith(`${path}/`));
	const step = `level-${Math.min(level, 12)}`;
	if (entry.kind === "folder") {
		return (
			<li>
				<button
					type="button"
					className={step}
					aria-expanded={open}
					onClick={() => setOpen(!open)}
				>
					<Icon name={open ? "chevron" : "chevronRight"} size={13} />
					<Icon name="folder" size={15} />
					<span>{entry.name}</span>
				</button>
				{open && <Folder tree={tree} path={path} level={level + 1} />}
			</li>
		);
	}
	return (
		<li>
			<a
				className={step}
				aria-current={path === tree.current ? "page" : undefined}
				href={fileHref(tree.org, tree.repo, path, tree.at)}
			>
				<span className="gap" />
				<Icon name="file" size={15} />
				<span>{entry.name}</span>
			</a>
		</li>
	);
}
