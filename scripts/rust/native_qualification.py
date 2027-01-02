#!/usr/bin/env python3
"""Run the per-host native Rust qualification, one cargo invocation per configuration.

Each group names one cargo configuration (package, features, targets) and the
test filters that must run for it on a native host. A group builds once and
runs all its filters together, instead of one cargo invocation (and one
re-check of every test executable) per filter.

Every filter must match at least one runnable (not ignored) test on the host,
so a renamed, moved or removed test fails the gate with the filter named,
instead of passing with nothing run. Each cargo exit status is checked.
"""

import argparse
import platform
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = "rust/Cargo.toml"
# Hosted CI runs Windows and macOS only: scripts/rust/check.sh and the headless
# job run every one of these tests on Linux, where this stays a local check.
HOSTS = ("Linux", "Windows", "macOS")
ALL = HOSTS
UNIX = ("Linux", "macOS")
WINDOWS = ("Windows",)
LINUX = ("Linux",)
MACOS = ("macOS",)

# `--tests` selects the library's unit tests, binaries and integration tests,
# and leaves out doctests (Rust quality runs those on Linux).
LIB = ("--lib",)
TESTS = ("--tests",)


@dataclass(frozen=True)
class Filter:
    text: str
    hosts: tuple = ALL


@dataclass(frozen=True)
class Group:
    shard: str
    title: str
    package: str
    targets: tuple
    filters: tuple
    features: tuple = ()
    test_args: tuple = ()

    def command(self):
        return [
            "cargo",
            "test",
            "--locked",
            "--manifest-path",
            MANIFEST,
            "-p",
            self.package,
            *self.features,
            *self.targets,
        ]


def f(text, hosts=ALL):
    return Filter(text, hosts)


GROUPS = (
    Group(
        "torch",
        "Torch and version management",
        "pumas-app-manager",
        TESTS,
        (
            f("torch_alternatives"),
            f("version_manager::managed_python::tests"),
            f("version_manager::torch_preview::tests", LINUX),
            f("version_manager::torch_verified::tests"),
            f("restart_falls_back_from_invalid_active_torch_to_verified_default", WINDOWS),
            f("locked_stage_stays_owned", WINDOWS),
            # Acquisition workspace cleanup must run on every native host.
            f("native_"),
            # Upstream's Windows trellis.cpp zips install the server beside its DLLs.
            f("trellis_cpp_windows_zips_install_the_server_beside_its_dlls", WINDOWS),
            # stable-diffusion.cpp from fixtures of upstream's zips (no real
            # build is downloaded): this host's zips extract with the server
            # Pumas launches (sd-server.exe on Windows) beside its libraries,
            # and a zip without it or a tag without a build is refused.
            f("version_manager::installer::sd_cpp::tests"),
            # This host's Strata Control archive, of upstream's layout and asset
            # name, unpacks and installs each engine through its own launcher
            # (a stand-in; no real Strata package is downloaded or run).
            f("version_manager::installer::strata::tests"),
            # A connector's program is downloaded from a loopback site,
            # checked, asked for its version, switched to and gone back to
            # with this host's files and processes (a stand-in; no real
            # connector is downloaded).
            f("executable_installs::"),
            f("release_binary::"),
        ),
    ),
    Group(
        "default-features",
        "Library unit tests",
        "pumas-library",
        LIB,
        (
            f("copied_import"),
            # Imports seeded into a download destination: renames and removals
            # of staged directories must work with Windows handle semantics.
            f("api::import_source::tests"),
            f("model_library::download_recovery::tests"),
            f("model_library::library::tests"),
            f("path_identity_tests"),
            f("display_identity_strips_drive_and_unc_verbatim_prefixes_without_io", WINDOWS),
            f("shard_discovery"),
            f("shard_startup_tests"),
            f("test_recover_incomplete_shards_async_detects_missing_shard_set"),
            f("test_find_interrupted_downloads_async_detects_partial_download_dir"),
            # The Torch sidecar's own validator accepts the library's model
            # paths (canonical `\\?\` form on Windows) under the roots Pumas
            # passes it, and refuses a path outside them.
            f("runtime_profiles::launch_specs::torch_tests::torch_model_roots_admit"),
            f("runtime_profiles::launch_specs::torch_tests::joined_model_roots"),
            # trellis.cpp, llama.cpp (dedicated and router),
            # stable-diffusion.cpp and Strata (through its own launcher)
            # profiles' process trees start, own their listener, restart and
            # stop with nothing left running (Unix process groups, Windows
            # Jobs); a router commits a preset edit through its owning worker,
            # and refuses one once its server has exited; macOS refuses
            # trellis.cpp with the reason.
            f("runtime_profiles::process_owner::platform_tests::"),
            # A router preset replaced by rename (NTFS creation-time
            # tunnelling included) or edited in place is detected.
            f("router_model_operation::tests::preset_version_detects_replacement_and_edit"),
            # Today's upstream Windows and macOS llama.cpp archives list as
            # the builds Pumas installs.
            f("network::github::tests::llama_cpp_windows_and_macos_listings"),
            # The trellis.cpp restart policy reads process and host memory.
            f("system::memory::tests"),
            f("trellis_cpp_distribution::tests"),
            # stable-diffusion.cpp: asset selection by OS, arch and GPU against
            # upstream's current and past asset names, the driver refusal, the
            # sd_serve listener and the command line Pumas builds (server,
            # components, scratch and key). Its stand-in lifecycle runs with
            # process_owner::platform_tests above. No GPU or model is used.
            f("sd_cpp_distribution::tests"),
            f("runtime_profiles::launch_specs::sd_serve_tests"),
            f("api::state_runtime_profiles::tests::sd_cpp_"),
            # Basalt on every platform it publishes: the archive by OS and
            # arch, the server requirements its archive declares, the slot
            # flags its help declares, and a launch refused before Basalt runs
            # when the host lacks cuBLAS or the Visual C++ runtime the engine
            # links (stub engines: a PE on Windows, an ELF on Linux).
            f("basalt_distribution::tests"),
            f("a_windows_launch_without_cublas_or_the_msvc_runtime", WINDOWS),
            # Reading the libraries a native file links (ELF and PE).
            f("native_links::tests"),
            # Strata's packages for every platform from feeds with upstream's
            # exact asset names, and the AMD targets read from KFD topology.
            f("strata_distribution::tests"),
            f("platform::amd_gpu::tests"),
            # Loopback is among the adapters Windows lists for network access.
            f("platform::windows_adapters::tests", WINDOWS),
            # Library volumes (ADR 0013): filesystem facts (FAT, network,
            # read-only), the symbolic-link probe, links replacing files in
            # one rename (Windows file symbolic links), native libraries
            # kept on the primary volume, and a model moved to a volume and
            # back with each refusal proven before any copy.
            f("model_library::volumes::filesystem::tests"),
            f("model_library::volumes::journal::tests::links_replace_files_in_one_rename"),
            f("model_library::volumes::placement::tests::onnx_directories_move_whole"),
            f("model_library::volumes::placement::tests::volume_roots_match_links"),
            # An app's link to a model, as Windows reads its target back.
            f("model_library::mapper::tests::an_apps_link_to_the_model"),
            # Test servers tell a foreign request apart without reading it.
            f("test_http::tests"),
            # Whether the folder at a registered place is the volume.
            f("model_library::volumes::registry::tests::"),
            # One lock and one marker at the top of a drive.
            f("model_library::volumes::drive_lock::tests::"),
            f("model_library::volumes::main_drive::tests::"),
            # Interrupted moves at every phase and their recovery (Unix).
            f("model_library::library::volume_moves::volume_moves_tests::", UNIX),
            # Models at home on a volume, stopped at every step (ADR 0019).
            f("model_library::library::volume_moves::volume_homes_tests::", UNIX),
            f("model_library::library::volume_moves::volume_migration_tests::", UNIX),
            f("model_library::library::volume_moves::volume_platform_tests::"),
            # A real drive at a new letter or mount point.
            f("model_library::library::volume_moves::volume_places_tests::"),
            # A drive that is gone for good.
            f("model_library::library::volume_moves::volume_forget_tests::"),
            # A drive opened by itself, or added to another library.
            f("model_library::library::volume_moves::volume_alone_tests::"),
            # Downloads that go straight to a drive.
            f("api::volume_download_tests::"),
            f("model_library::download_recovery::volume_identity::tests", UNIX),
        ),
        test_args=("--nocapture",),
    ),
    Group(
        "default-features",
        "Library unit and integration tests",
        "pumas-library",
        TESTS,
        (
            f("retained_location"),
            # Reserved acquisition workspace custody must run on every native host.
            f("acquisition::workspace::tests"),
            f("copied_import_nested_native_publication_rebinds_exact_payload", WINDOWS),
            f("model_library::package_facts::gguf::tests"),
            f("gguf_inspector_revision_invalidates_legacy_fingerprint_only_for_gguf"),
            f(
                "intent_api_tests::gguf_header_quantization_matches_canonical_label_but_filename_is_not_proof"
            ),
            f(
                "package_facts_resolution::stale_gguf_detail_and_summary_reinspect_raw_header_before_becoming_fresh"
            ),
            f("model_library::importer::tests"),
            f("model_library::sharding::tests"),
            f("registry::library_registry::tests"),
            # A failed start keeps its registry claim (formerly
            # startup_guard_cannot_delete_a_successor_or_promoted_instance).
            f("failed_construction_retains_claim_instead_of_asserting_initializer_cessation"),
            f("intent_ipc_tests::"),
            f("test_venv_python_path"),
            # Held-parent renames, including replacing a target another handle has open.
            f("platform::capability_fs::tests", WINDOWS),
            f("platform::linux_group", LINUX),
            f(
                "owned_sse_observes_external_load_unload_reconnect_and_drains_before_replacement",
                LINUX,
            ),
            # A quiet or busy router stays current; one unheard for its lease
            # is lost (formerly silent_sse_expires_its_lease_...).
            f("router_unheard_for_the_lease_retains_rows_without_gateway_authority", LINUX),
            f("silent_sse_of_an_answering_router_keeps_the_observation_current", LINUX),
            f("unanswered_reads_inside_the_lease_keep_the_router_current", LINUX),
            f("a_change_announced_while_the_router_is_busy_is_sampled_once_it_answers", LINUX),
            f(
                "a_change_the_router_does_not_announce_is_observed_after_the_quiet_interval",
                LINUX,
            ),
            # A catalog reload a busy router answers late settles without
            # uncertainty.
            f(
                "a_reload_a_busy_router_answers_late_settles_once_its_model_list_confirms_it",
                LINUX,
            ),
            # It is never awaited past its window, through stream chatter or
            # a reconnect.
            f("observer_tests::an_unconfirmed_reload_", LINUX),
            # Unix process groups and Windows Jobs share one test module; on
            # macOS a bound group ends with its supervisor, and its watcher
            # ends it once reparented even if the pipe is held open.
            f("platform::managed_child"),
            # A connector's secrets on inherited pipe handles and its
            # Ctrl-Break drain in a console process group of its own.
            f("connectors::process::windows_tests", WINDOWS),
            # Binary profile launches through the API: llama.cpp
            # spawns on every host (a missing binary fails the spawn with the
            # profile's reason).
            f("api_tests::test_launch_llama_cpp_router_profile_reports_profile_scoped_failure"),
            f("api_tests::test_launch_llama_cpp_dedicated_profile_requires_model_binding"),
        ),
        test_args=("--nocapture",),
    ),
    Group(
        "inference-disabled",
        "S3 acquisition",
        "pumas-library",
        ("--test", "integration"),
        (
            # Linux runs these in the headless job. Publication, cold reconcile
            # and stage cleanup rename and reopen files, so Windows handle and
            # path semantics need their own run on every pull request. They
            # run in parallel, as in the release job: the #274 hang needed one
            # API's watcher to stop while another test was reading a directory.
            f("s3_acquisition::", WINDOWS),
        ),
        # One feature set for this shard's library, shared with its
        # acquisition joins step: another one compiles the library again.
        features=("--no-default-features", "--features", "s3,hf-client"),
    ),
    Group(
        "inference-disabled",
        "Inference-disabled library",
        "pumas-library",
        TESTS,
        (f("retained_location"),),
        features=("--no-default-features", "--features", "s3,hf-client"),
    ),
    Group(
        "default-features",
        "RPC",
        "pumas-rpc",
        TESTS,
        (
            f("http_transport::tests"),
            f(
                "integration_tests::tests::rpc_shutdown_exits_after_delivering_acknowledgement_and_ending_sse"
            ),
            f(
                "integration_tests::tests::http_admission_rejects_untrusted_sources_before_rpc_dispatch"
            ),
            f(
                "integration_tests::tests::unix_termination_signals_complete_the_owned_shutdown",
                UNIX,
            ),
            # The sd-server serve path against a loopback stand-in: it reads
            # the recipe and capabilities with a bearer key, and refuses a
            # declaration the recipe does not fit with the reason.
            f("handlers::serving_sd_cpp::tests"),
            f("sd_cpp_runtime::tests"),
            # Network access (ADR 0020) over real loopback sockets: this
            # host's own addresses are listed (Windows adapters are read
            # directly), and the key check, route list, limits and turning
            # off hold with its sockets and files.
            f("network_listener::"),
            # Installing, enrolling with, draining and ending a stand-in
            # connector (a shell script). Windows does it with the real
            # ct-agent in the connector E2E job.
            f("connector_supervisor::tests::", MACOS),
        ),
        # As the shutdown step before it builds this package.
        features=("--features", "test-support"),
    ),
    Group(
        "inference-disabled",
        "Inference-disabled RPC",
        "pumas-rpc",
        TESTS,
        (f("http_transport::tests"),),
        # As the shutdown step before it builds this package.
        features=("--no-default-features", "--features", "test-support"),
    ),
)

SHARDS = tuple(dict.fromkeys(group.shard for group in GROUPS))
# Every shard in one job, for a host whose runners are scarce.
ALL_SHARDS = "all"


def host_name(system=None):
    system = system or platform.system()
    return {"Linux": "Linux", "Windows": "Windows", "Darwin": "macOS"}.get(system, system)


def active_filters(group, host):
    return [item.text for item in group.filters if host in item.hosts]


def listed_tests(output):
    suffix = ": test"
    return {line[: -len(suffix)] for line in output.splitlines() if line.endswith(suffix)}


def unmatched_filters(filters, runnable):
    return [text for text in filters if not any(text in name for name in runnable)]


def run_cargo(arguments):
    print("+ " + " ".join(arguments), flush=True)
    return subprocess.run(arguments, cwd=ROOT, text=True, capture_output=True)


def checked_list(command, filters, extra=()):
    listed = run_cargo([*command, "--", "--list", *extra, *filters])
    if listed.returncode != 0:
        sys.stdout.write(listed.stdout)
        sys.stderr.write(listed.stderr)
        raise SystemExit(f"Listing tests failed with exit status {listed.returncode}")
    return listed_tests(listed.stdout)


def run_group(group, host):
    """Run one group's filters; raise SystemExit with the reason it failed."""
    filters = active_filters(group, host)
    if not filters:
        return
    print(f"::group::{group.title} ({group.package} {' '.join(group.features + group.targets)})")
    try:
        command = group.command()
        runnable = checked_list(command, filters) - checked_list(command, filters, ("--ignored",))
        missing = unmatched_filters(filters, runnable)
        if missing:
            raise SystemExit(
                f"{group.title}: no runnable test on {host} matches "
                + ", ".join(repr(text) for text in missing)
                + "; a renamed or removed test must be updated here"
            )
        print(f"{len(runnable)} tests match {len(filters)} filters", flush=True)
        # Every test binary runs, so one failure does not hide those after it.
        run = [*command, "--no-fail-fast", "--", *group.test_args, *filters]
        print("+ " + " ".join(run), flush=True)
        executed = subprocess.run(run, cwd=ROOT)
        if executed.returncode != 0:
            raise SystemExit(f"{group.title}: tests failed with exit status {executed.returncode}")
    finally:
        print("::endgroup::", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--shard", choices=(*SHARDS, ALL_SHARDS), required=True)
    args = parser.parse_args()
    host = host_name()
    if host not in HOSTS:
        raise SystemExit(f"Unsupported native host {platform.system()!r}")
    # A CI run is long: run every group and report every failure together.
    failures = []
    for group in GROUPS:
        if args.shard in (group.shard, ALL_SHARDS):
            try:
                run_group(group, host)
            except SystemExit as failure:
                print(f"::error::{failure}", flush=True)
                failures.append(str(failure))
    if failures:
        raise SystemExit("Native qualification failed:\n  " + "\n  ".join(failures))


if __name__ == "__main__":
    main()
