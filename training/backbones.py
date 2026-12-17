"""Every model fetched from the Hub, pinned to the commit it is read at."""

from __future__ import annotations

import re
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol, cast, overload

if TYPE_CHECKING:
    from collections.abc import Callable

    from transformers import (
        AutoConfig,
        AutoModel,
        AutoModelForCausalLM,
        AutoModelForMaskedLM,
        AutoTokenizer,
        PretrainedConfig,
        PreTrainedModel,
        PreTrainedTokenizerBase,
    )

    type ModelLoader = type[AutoModel | AutoModelForMaskedLM | AutoModelForCausalLM]

COMMIT = re.compile(r"[0-9a-f]{40}")


@dataclass(frozen=True)
class Backbone:
    revision: str
    remote_code: bool = False
    # Set when that code lives in another repository: transformers fetches it at main unless
    # given a commit, whatever `revision` says.
    code_repository: str | None = None
    code_revision: str | None = None


BACKBONES: dict[str, Backbone] = {
    "intfloat/multilingual-e5-large-instruct": Backbone("274baa43b0e13e37fafa6428dbc7938e62e5c439"),
    "intfloat/multilingual-e5-large": Backbone("3d7cfbdacd47fdda877c5cd8a79fbcc4f2a574f3"),
    "intfloat/multilingual-e5-base": Backbone("d128750597153bb5987e10b1c3493a34e5a4502a"),
    "intfloat/multilingual-e5-small": Backbone("614241f622f53c4eeff9890bdc4f31cfecc418b3"),
    "Qwen/Qwen3-Embedding-4B": Backbone("5cf2132abc99cad020ac570b19d031efec650f2b"),
    "xlm-roberta-base": Backbone("e73636d4f797dec63c3081bb6ed5c7b0bb3f2089"),
    "FacebookAI/xlm-roberta-large": Backbone("c23d21b0620b635a76227c604d44e43a9f0ee389"),
    "microsoft/mdeberta-v3-base": Backbone("faf660b811036d7b6dfc53aacfe5281447d4e2c6"),
    "Alibaba-NLP/gte-multilingual-base": Backbone(
        "9bbca17d9273fd0d03d5725c7a4b0f6b45142062",
        remote_code=True,
        code_repository="Alibaba-NLP/new-impl",
        code_revision="40ced75c3017eb27626c9d4ea981bde21a2662f4",
    ),
    "BAAI/bge-m3": Backbone("9a0624b896d81da7492a910ffa53731274b6cf3d"),
    "BAAI/bge-reranker-v2-m3": Backbone("953dc6f6f85a1b2dbfca4c34a2796e7dde08d41e"),
    "jhu-clsp/mmBERT-base": Backbone("ca5b84ba39fb0531402e727a3d9a50626d9f522c"),
    "jhu-clsp/mmBERT-small": Backbone("461475a70b192efcbb760df5541d3825b07c4d5b"),
    "ibm-granite/granite-embedding-311m-multilingual-r2": Backbone(
        "44399559930365213510b1ee2eb15ded83374f0e"
    ),
    "nomic-ai/nomic-embed-text-v2-moe": Backbone(
        "1066b6599d099fbb93dfcb64f9c37a7c9e503e85",
        remote_code=True,
        code_repository="nomic-ai/nomic-bert-2048",
        code_revision="7710840340a098cfb869c4f65e87cf2b1b70caca",
    ),
    "EuroBERT/EuroBERT-610m": Backbone(
        "d9af784ed20db6c2096e335ec6a67dd4a219924c", remote_code=True
    ),
    "Qwen/Qwen3-Embedding-0.6B": Backbone("97b0c614be4d77ee51c0cef4e5f07c00f9eb65b3"),
    "Qwen/Qwen3-Reranker-0.6B": Backbone("e61197ed45024b0ed8a2d74b80b4d909f1255473"),
    "microsoft/harrier-oss-v1-0.6b": Backbone("f9b9dc8d367d443f2479d27aa5d8d2850c0774ee"),
    "Qwen/Qwen3-4B-Instruct-2507": Backbone("cdbee75f17c01a7cc42f958dc650907174af0554"),
}

DECIDED = frozenset({"revision", "trust_remote_code", "code_revision", "local_files_only"})


class UnpinnedBackboneError(ValueError): ...


class Loader[T](Protocol):
    def from_pretrained(self, name: str | Path, /, **options: object) -> T: ...


def _overridden_message(overridden: set[str] | frozenset[str], name: str | Path) -> str:
    return (
        f"{', '.join(sorted(overridden))} for {name!r} comes from training/backbones.py, "
        "not from the caller"
    )


def pinning(name: str | Path) -> dict[str, Any]:
    if Path(name).is_dir():
        return {"trust_remote_code": False, "local_files_only": True}
    backbone = BACKBONES.get(str(name))
    if backbone is None:
        msg = (
            f"{name!r} is neither a pinned backbone nor a directory. To use a model from the "
            "Hub, add it to BACKBONES in training/backbones.py with the full commit it is to be "
            "read at (huggingface_hub.HfApi().model_info(name).sha, or the snapshot under "
            "~/.cache/huggingface/hub it was trained on), and remote_code=True only if "
            "config.json at that commit has an auto_map, naming the repository and commit of "
            "the code it points to when that is another repository."
        )
        raise UnpinnedBackboneError(msg)
    arguments: dict[str, Any] = {
        "revision": backbone.revision,
        "trust_remote_code": backbone.remote_code,
    }
    if backbone.code_revision is not None:
        arguments["code_revision"] = backbone.code_revision
    return arguments


@overload
def load(
    loader: type[AutoTokenizer], name: str | Path, **options: object
) -> PreTrainedTokenizerBase: ...
@overload
def load(loader: type[AutoConfig], name: str | Path, **options: object) -> PretrainedConfig: ...
@overload
def load(loader: ModelLoader, name: str | Path, **options: object) -> PreTrainedModel: ...
@overload
def load[T](loader: Loader[T], name: str | Path, **options: object) -> T: ...
def load(loader: object, name: str | Path, **options: object) -> object:
    overridden = DECIDED & options.keys()
    if overridden:
        raise UnpinnedBackboneError(_overridden_message(overridden, name))
    loaded = cast("Loader[object]", loader).from_pretrained(name, **pinning(name), **options)
    # transformers' tokenizer classes save every keyword they are given into tokenizer_config.json.
    init_kwargs: object = getattr(loaded, "init_kwargs", None)
    if isinstance(init_kwargs, dict):
        cast("dict[str, object]", init_kwargs).pop("code_revision", None)
    return loaded


def snapshot(name: str) -> Path:
    if Path(name).is_dir():
        return Path(name)
    backbone = BACKBONES.get(name)
    if backbone is None or backbone.remote_code:
        pinning(name)
        msg = f"{name!r} runs code of its own, so load it through `load`"
        raise UnpinnedBackboneError(msg)
    # Heavy import, kept out of module start-up.
    import huggingface_hub  # ruff: ignore[import-outside-top-level]

    # huggingface_hub annotates its proxies parameter with a bare Dict.
    download = cast("Callable[..., str]", huggingface_hub.snapshot_download)  # pyright: ignore[reportUnknownMemberType]
    return Path(download(name, revision=backbone.revision))


def shape(name: str | Path, **options: object) -> PreTrainedModel:
    from accelerate import init_empty_weights  # ruff: ignore[import-outside-top-level]
    from transformers import AutoConfig, AutoModel  # ruff: ignore[import-outside-top-level]

    overridden = DECIDED & options.keys()
    if overridden:
        raise UnpinnedBackboneError(_overridden_message(overridden, name))
    # From a config, remote code is fetched by the name the config gives, not at the pinned commit.
    if pinning(name)["trust_remote_code"]:
        return load(AutoModel, name, **options)
    config = load(AutoConfig, name)
    # transformers leaves from_config's parameters unannotated.
    build = cast("Callable[..., PreTrainedModel]", AutoModel.from_config)  # pyright: ignore[reportUnknownMemberType]
    with init_empty_weights(include_buffers=False):
        return build(config, **options)
