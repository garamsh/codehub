import { useAuthorName } from "./author";
import type { By } from "./data";
import amber from "./design/bot/body-amber.webp";
import indigo from "./design/bot/body-indigo.webp";
import lime from "./design/bot/body-lime.webp";
import orange from "./design/bot/body-orange.webp";
import rose from "./design/bot/body-rose.webp";
import teal from "./design/bot/body-teal.webp";
import glasses from "./design/bot/face-glasses.webp";
import antenna from "./design/bot/head-antenna.webp";
import beanie from "./design/bot/head-beanie.webp";
import cap from "./design/bot/head-cap.webp";
import hardhat from "./design/bot/head-hardhat.webp";
import headset from "./design/bot/head-headset.webp";

const BODIES = [indigo, amber, teal, orange, rose, lime];
const HEADS = [headset, hardhat, cap, beanie, antenna, glasses];

/** The layers a bot is drawn from, the same for the same name every time. */
export function botLayers(subject: string): string[] {
	let hash = 2166136261;
	for (const char of subject) {
		hash = Math.imul(hash ^ (char.codePointAt(0) ?? 0), 16777619) >>> 0;
	}
	const body = BODIES[hash % BODIES.length] ?? indigo;
	const head = HEADS[Math.floor(hash / BODIES.length) % HEADS.length];
	return head ? [body, head] : [body];
}

/** The circle that stands for who made a change: a bot's head, or a person's first letter. It
 * is decoration beside the name, so assistive technology does not read it. */
export function Face({ by }: { by: By }) {
	const name = useAuthorName(by);
	if (by.actor) {
		return (
			<span className="face bot" aria-hidden="true">
				{botLayers(by.actor.subject).map((layer) => (
					<img key={layer} src={layer} alt="" />
				))}
			</span>
		);
	}
	return (
		<span className="face" aria-hidden="true">
			{name ? Array.from(name.short)[0]?.toUpperCase() : "?"}
		</span>
	);
}
