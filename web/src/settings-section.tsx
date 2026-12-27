import { Icon } from "./icons";

/** A section's heading, a link to its own address, with the button that adds to it. */
export function SectionHead({
	id,
	title,
	action,
	onAction,
}: {
	id: string;
	title: string;
	action?: string;
	onAction?: () => void;
}) {
	return (
		<div className="set-head">
			<h2 id={`${id}-title`}>
				<a href={`#${id}`}>{title}</a>
			</h2>
			{action && (
				<button type="button" className="button" onClick={onAction}>
					<Icon name="plus" size={14} />
					{action}
				</button>
			)}
		</div>
	);
}
