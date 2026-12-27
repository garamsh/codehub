import { type ReactNode, useState } from "react";

/** A button that opens a panel under it, closed by Escape or by focus leaving both. */
export function Popover({
	className,
	label,
	button,
	closes = false,
	children,
}: {
	className: string;
	label?: string;
	button: ReactNode;
	/** Whether choosing a button of the panel closes it. */
	closes?: boolean;
	children: ReactNode;
}) {
	const [open, setOpen] = useState(false);
	return (
		// biome-ignore lint/a11y/noStaticElementInteractions: it only hears its own controls' keys and focus.
		<div
			className="popover"
			onKeyDown={(event) => {
				if (event.key === "Escape") {
					setOpen(false);
					event.currentTarget.querySelector("button")?.focus();
				}
			}}
			onBlur={(event) => {
				if (!event.currentTarget.contains(event.relatedTarget)) {
					setOpen(false);
				}
			}}
		>
			<button
				type="button"
				className={className}
				aria-label={label}
				aria-expanded={open}
				onClick={() => setOpen(!open)}
			>
				{button}
			</button>
			{open && (
				// biome-ignore lint/a11y/noStaticElementInteractions: it only hears its buttons' clicks.
				// biome-ignore lint/a11y/useKeyWithClickEvents: a button's key press is a click.
				<div
					className="menu"
					onClick={(event) => {
						if (closes && (event.target as Element).closest("button")) {
							setOpen(false);
							event.currentTarget.parentElement
								?.querySelector("button")
								?.focus();
						}
					}}
				>
					{children}
				</div>
			)}
		</div>
	);
}
