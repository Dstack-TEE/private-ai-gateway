import { Image, Text, token, View, type ImageAsset } from "nsh";
import claudeCodeIcon from "@lobehub/icons-static-svg/icons/claudecode-color.svg";
import codexIcon from "@lobehub/icons-static-svg/icons/codex-color.svg";
import deepSeekIcon from "@lobehub/icons-static-svg/icons/deepseek-color.svg";
import hermesIcon from "@lobehub/icons-static-svg/icons/hermesagent.svg";
import openCodeIcon from "@lobehub/icons-static-svg/icons/opencode.svg";
import openClawIcon from "@lobehub/icons-static-svg/icons/openclaw-color.svg";
import piIcon from "@lobehub/icons-static-svg/icons/pi.svg";
import ohMyPiIcon from "../assets/oh-my-pi.svg";
import anthropic from "@lobehub/icons-static-svg/icons/anthropic.svg";
import bfl from "@lobehub/icons-static-svg/icons/bfl.svg";
import google from "@lobehub/icons-static-svg/icons/google-color.svg";
import huggingface from "@lobehub/icons-static-svg/icons/huggingface-color.svg";
import meta from "@lobehub/icons-static-svg/icons/meta-color.svg";
import minimax from "@lobehub/icons-static-svg/icons/minimax-color.svg";
import mistral from "@lobehub/icons-static-svg/icons/mistral-color.svg";
import moonshot from "@lobehub/icons-static-svg/icons/moonshot.svg";
import openai from "@lobehub/icons-static-svg/icons/openai.svg";
import qwen from "@lobehub/icons-static-svg/icons/qwen-color.svg";
import xiaomi from "@lobehub/icons-static-svg/icons/xiaomimimo.svg";
import zai from "@lobehub/icons-static-svg/icons/zai.svg";
import phala from "../assets/service-phala.svg";
import redpill from "../assets/service-redpill.png";
// RedPill catalog marks from https://redpill.ai/provider-icons/.
import athMaas from "../assets/ath-maas.png";
import paddle from "../assets/paddlepaddle.png";
import type { ServiceProvider } from "../../shared/contracts";
import { Icon } from "./Icon";
import { icons } from "./icons";

const agentIcons = new Map<string, ImageAsset>([
  ["codex", codexIcon],
  ["claude-code", claudeCodeIcon],
  ["dsh", deepSeekIcon],
  ["opencode", openCodeIcon],
  ["pi", piIcon],
  ["oh-my-pi", ohMyPiIcon],
  ["hermes", hermesIcon],
  ["openclaw", openClawIcon],
]);

/** History can include the Local API and clients absent from the current installation. */
export function AgentMark(props: { id?: string; name: string; compact?: boolean }) {
  const source = () => agentIcons.get(props.id ?? "");
  return <View class="shrink-0 items-center justify-center overflow-hidden rounded-full border border-border"
    classList={{ "size-6": !!props.compact, "size-8": !props.compact, "bg-neutral-950": props.id === "oh-my-pi", "bg-white": !!source() && props.id !== "oh-my-pi" }}>
    <If when={source()} else={
      <If when={props.id && props.id !== "local-tools"} else={<Icon source={props.id ? icons.monitor : icons.bot} muted />}>
        <Text class="text-xs font-semibold text-muted-foreground">{props.name.slice(0, 2).toUpperCase()}</Text>
      </If>
    }>
      {(icon) => <Image src={icon()} accessibilityElementsHidden class={props.compact ? "size-4" : "size-5"} style={{ objectFit: "contain" }} />}
    </If>
  </View>;
}

const providerMarks: Record<ServiceProvider, ImageAsset> = {
  phala, redpill, custom: icons.network,
};

export function providerMark(provider?: ServiceProvider) {
  return provider ? providerMarks[provider] : undefined;
}

/** Use the publisher before the slash, even when a fine-tune names another model. */
const publishers = new Map<string, ImageAsset>([
  ["anthropic", anthropic],
  ["ath-maas", athMaas],
  ["black-forest-labs", bfl],
  ["deepseek", deepSeekIcon],
  ["google", google],
  ["meta-llama", meta],
  ["minimax", minimax],
  ["mistralai", mistral],
  ["moonshotai", moonshot],
  ["openai", openai],
  ["paddlepaddle", paddle],
  ["phala", phala],
  ["qwen", qwen],
  ["redpill", redpill],
  ["sentence-transformers", huggingface],
  ["xiaomi", xiaomi],
  ["z-ai", zai],
]);

export function BrandMark(props: { source: ImageAsset; large?: boolean; selected?: boolean }) {
  return <If when={props.source === icons.network} else={
    <Image src={props.source} accessibilityElementsHidden class={props.large ? "size-6 shrink-0" : "size-4 shrink-0"} style={{ objectFit: "contain" }} />
  }>
    <Icon source={icons.network} muted color={props.selected ? token("primary-foreground") : undefined} />
  </If>;
}

export function ModelMark(props: { id: string; small?: boolean }) {
  const source = () => {
    const slash = props.id.indexOf("/");
    return slash > 0 ? publishers.get(props.id.slice(0, slash).toLowerCase()) : undefined;
  };
  return <View class="shrink-0 items-center justify-center overflow-hidden rounded-full" classList={{ "bg-white": Boolean(source()), "size-6": !props.small, "size-4": !!props.small }}>
    <If when={source()} else={<Icon source={icons.boxes} size={props.small ? 12 : 16} muted />}>
      {(logo) => <Image src={logo()} accessibilityElementsHidden class={props.small ? "size-3" : "size-4"} style={{ objectFit: "contain" }} />}
    </If>
  </View>;
}
