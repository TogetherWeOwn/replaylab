"""Select one complete set of verified client libraries, then bind their named addresses."""

import ctypes as C
import re
from typing import NamedTuple

from engine_host import require


class Client(NamedTuple):
    bind_panorama: int
    boundary_index: int
    camera_tracker: int
    client_type: int
    client_ui_type: int
    config_type: int
    controller_pawn: int
    current_camera: int
    director: int
    director_state: int
    entity_factory: int
    entity_factory_type: int
    entity_system: int
    entity_system_type: int
    game_resources: int
    input_service: int
    local_pawn: int
    loop_delegate: int
    loop_delegate_type: int
    loop_dependency: int
    loop_factory: int
    loop_factory_type: int
    loop_service: int
    loop_state: int
    loop_type: int
    manifest_task_type: int
    observer_controller: int
    observer_pawn_type: int
    observer_services_type: int
    observer_slot: int
    panels: int
    panorama_client: int
    panorama_engine: int
    physics: int
    render_device: int
    scene_system: int
    scene_utils: int
    select_director: int
    server_engine: int
    set_abs_angles: int
    set_abs_origin: int
    set_camera_angles: int
    set_view_angles: int
    startup: int
    subclass_system: int
    subclass_system_type: int
    system_event_count: int
    system_event_table: int
    ui_layout: int
    ui_root: int
    view_owner: int


class Server(NamedTuple):
    base_options_type: int
    boundary_event: int
    config_owner: int
    config_owner_type: int
    config_type: int
    configure_local: int
    convars: int
    decals: int
    decals_type: int
    entities: int
    init_payload: int
    init_session: int
    jobs: int
    jobs_type: int
    level_data: int
    level_service: int
    local_ready: int
    local_registry: int
    lookup_local: int
    loop_delegate: int
    loop_factory: int
    loop_factory_type: int
    loop_type: int
    manifest_task_type: int
    pending_jobs: int
    session_message_type: int
    session_options_type: int
    startup_count: int
    startup_objects: int
    subclass_factory: int
    subclass_registry: int
    subclass_system: int
    subclass_system_type: int
    update_jobs: int


class Panorama(NamedTuple):
    engine_type: int
    window_type: int


class PanoramaClient(NamedTuple):
    ui_engine: int


TYPES = {
    "client": Client,
    "server": Server,
    "panorama": Panorama,
    "panoramauiclient": PanoramaClient,
}


def addresses(kind, values):
    require(
        set(values) == set(kind._fields), "Unexpected symbol names for " + kind.__name__
    )
    for value in values.values():
        require(
            isinstance(value, str) and re.fullmatch("0x[1-9a-f][0-9a-f]{3,6}", value),
            "Invalid module address",
        )
    return kind(**{key: int(value, 16) for key, value in values.items()})


def match_variant(variants, digests):
    require(set(digests) == set(TYPES), "Incomplete game libraries")
    matches = [v for v in variants if v["hashes"] == digests]
    require(
        len(matches) == 1, "The installed game libraries need a verified client layout"
    )
    return matches[0]


def select_layout(variants, digests, *, steam_build=None):
    variant = match_variant(variants, digests)
    if steam_build is not None:
        for entry in variants:
            if "extended_build" in entry:
                require(
                    (entry is variant)
                    == (entry["extended_build"]["build"] == steam_build),
                    "Game libraries disagree with the Steam build",
                )
    symbols = variant["symbols"]
    require(set(symbols) == set(TYPES), "Incomplete client layout")
    return {name: addresses(kind, symbols[name]) for name, kind in TYPES.items()}


class Libraries(dict):
    client: Client
    server: Server
    panorama: Panorama
    panoramauiclient: PanoramaClient

    def __init__(self, base, layout):
        require(not base.keys() & layout.keys(), "Game libraries loaded too early")
        super().__init__(base)
        self.layout = layout

    def load(self, name, path):
        lib = C.CDLL(str(path))
        self[name] = lib
        if name in self.layout:
            entries = self.layout[name]
            setattr(self, name, type(entries)(*(lib._handle + x for x in entries)))
