import { Image, token, View, type ImageAsset } from "nsh";
import anthropic from "@lobehub/icons-static-svg/icons/anthropic.svg";
import bfl from "@lobehub/icons-static-svg/icons/bfl.svg";
import deepseek from "@lobehub/icons-static-svg/icons/deepseek-color.svg";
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
  ["deepseek", deepseek],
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

export function ModelMark(props: { id: string }) {
  const source = () => {
    const slash = props.id.indexOf("/");
    return slash > 0 ? publishers.get(props.id.slice(0, slash).toLowerCase()) : undefined;
  };
  return <View class="size-6 shrink-0 items-center justify-center overflow-hidden rounded-full" classList={{ "bg-white": Boolean(source()) }}>
    <If when={source()} else={<Icon source={icons.boxes} muted />}>
      {(logo) => <BrandMark source={logo()} />}
    </If>
  </View>;
}
