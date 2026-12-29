package com.jcoding.workflow;

import static org.assertj.core.api.Assertions.assertThat;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.List;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * Controller entry-point tests: timestamp helpers, the JSON job-start gate,
 * phase→prompt dispatch, and CLI argument parsing. Pure/in-memory and
 * temp-file based; no external systems.
 */
class ControllerTest {

    private record RunResult(int exitCode, String output) {
    }

    // -- due() ---------------------------------------------------------------

    @Test
    void dueTreatsMissingOrInvalidAsDue() {
        assertThat(Controller.due(null)).isTrue();
        assertThat(Controller.due("")).isTrue();
        assertThat(Controller.due("not-a-timestamp")).isTrue();
    }

    @Test
    void dueRespectsFutureAndPastTimestamps() {
        String future = OffsetDateTime.now(ZoneOffset.UTC).plusHours(1).toString();
        String past = OffsetDateTime.now(ZoneOffset.UTC).minusHours(1).toString();
        assertThat(Controller.due(future)).isFalse();
        assertThat(Controller.due(past)).isTrue();
    }

    // -- readJobControl() --

    @Test
    void jobStartTrueEnablesExecution(@TempDir Path tmp) throws Exception {
        Path control = tmp.resolve("job-control.json");
        Files.writeString(control, "{\"job_start\": true}");
        assertThat(Controller.readJobControl(control)).isTrue();
    }

    @Test
    void jobStartFalseOrMissingSkipsSafely(@TempDir Path tmp) throws Exception {
        Path control = tmp.resolve("job-control.json");
        Files.writeString(control, "{\"job_start\": false}");
        assertThat(Controller.readJobControl(control)).isFalse();

        Path empty = tmp.resolve("empty.json");
        Files.writeString(empty, "{}");
        assertThat(Controller.readJobControl(empty)).isFalse();

        assertThat(Controller.readJobControl(tmp.resolve("absent.json"))).isFalse();
    }

    @Test
    void jobStartNonBooleanIsNotTrue(@TempDir Path tmp) throws Exception {
        Path control = tmp.resolve("job-control.json");
        Files.writeString(control, "{\"job_start\": \"true\"}");
        assertThat(Controller.readJobControl(control)).isFalse();
    }

    // -- waitBackoffDecision() -----------------------------------------------

    @Test
    void waitBackoffDisabledByDefaultAlwaysProceeds() {
        // pollSeconds = 0 (default): behaviour is unchanged — always proceed,
        // clearing any stale marker, even on a passive wait.
        assertThat(Controller.waitBackoffDecision("WAITING_FOR_CI", "", 0, false))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_CLEAR);
        String future = OffsetDateTime.now(ZoneOffset.UTC).plusHours(1).toString();
        assertThat(Controller.waitBackoffDecision("WAITING_FOR_CI", future, 0, false))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_CLEAR);
    }

    @Test
    void waitBackoffSkipsPassiveWaitBeforeNextPoll() {
        String future = OffsetDateTime.now(ZoneOffset.UTC).plusMinutes(5).toString();
        for (String phase : new String[] {"WAITING_FOR_CI", "WAITING_FOR_CODEX_REVIEW",
                "WAITING_FOR_HUMAN_REVIEW", "WAITING_FOR_MANUAL_MERGE"}) {
            assertThat(Controller.waitBackoffDecision(phase, future, 300, false))
                    .as("phase %s should back off before next poll", phase)
                    .isEqualTo(Controller.WaitBackoff.SKIP);
        }
    }

    @Test
    void waitBackoffProceedsAndSchedulesWhenDue() {
        String past = OffsetDateTime.now(ZoneOffset.UTC).minusMinutes(1).toString();
        assertThat(Controller.waitBackoffDecision("WAITING_FOR_CI", past, 300, false))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_SCHEDULE);
        // No marker yet also counts as due.
        assertThat(Controller.waitBackoffDecision("WAITING_FOR_CI", "", 300, false))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_SCHEDULE);
    }

    @Test
    void waitBackoffNeverDelaysActivePhases() {
        String future = OffsetDateTime.now(ZoneOffset.UTC).plusMinutes(5).toString();
        // An active phase must never be delayed, even with a stale future marker.
        assertThat(Controller.waitBackoffDecision("IMPLEMENTING", future, 300, false))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_CLEAR);
        assertThat(Controller.waitBackoffDecision("FIXING_FEEDBACK", future, 300, false))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_CLEAR);
    }

    @Test
    void waitBackoffForceRunBypassesSkip() {
        String future = OffsetDateTime.now(ZoneOffset.UTC).plusMinutes(5).toString();
        assertThat(Controller.waitBackoffDecision("WAITING_FOR_CI", future, 300, true))
                .isEqualTo(Controller.WaitBackoff.PROCEED_AND_CLEAR);
    }

    // -- skipIsRepeat() ------------------------------------------------------

    @Test
    void skipIsRepeatOnlyWhenSignatureMatchesNonBlankPrevious() {
        // First skip of a state (no/blank previous marker) is never a repeat.
        assertThat(Controller.skipIsRepeat(null, "1|IMPLEMENTING|t1")).isFalse();
        assertThat(Controller.skipIsRepeat("", "1|IMPLEMENTING|t1")).isFalse();
        // Identical signature = repeat (log at DEBUG).
        assertThat(Controller.skipIsRepeat("1|IMPLEMENTING|t1", "1|IMPLEMENTING|t1")).isTrue();
        // Any change (phase advanced, heartbeat moved, new pid) = not a repeat.
        assertThat(Controller.skipIsRepeat("1|IMPLEMENTING|t1", "1|VERIFYING|t1")).isFalse();
        assertThat(Controller.skipIsRepeat("1|IMPLEMENTING|t1", "1|IMPLEMENTING|t2")).isFalse();
        assertThat(Controller.skipIsRepeat("1|IMPLEMENTING|t1", "2|IMPLEMENTING|t1")).isFalse();
    }

    // -- parseArgs() ---------------------------------------------------------

    @Test
    void versionOptionPrintsGradleVersionAndExitsSuccessfully(@TempDir Path root) throws IOException {
        String buildVersion = System.getProperty("jcoding.version");
        assertThat(buildVersion).isNotBlank();

        RunResult result = runCli(root, "--version");

        assertThat(result.exitCode()).isZero();
        assertThat(result.output())
                .isEqualTo("jcoding-automation " + buildVersion + System.lineSeparator());
        try (Stream<Path> entries = Files.list(root)) {
            assertThat(entries.toList()).isEmpty();
        }
    }

    @Test
    void versionOptionIgnoresInvalidConfigurationAndDoesNotMutateWorkspace(@TempDir Path root)
            throws IOException {
        Path configDir = Files.createDirectories(root.resolve("config"));
        Path config = configDir.resolve("config.json");
        Path jobControl = configDir.resolve("job-control.json");
        Files.writeString(config, "{not valid json");
        Files.writeString(jobControl, "{also not valid json");
        byte[] configBefore = Files.readAllBytes(config);
        byte[] jobControlBefore = Files.readAllBytes(jobControl);
        String buildVersion = System.getProperty("jcoding.version");
        assertThat(buildVersion).isNotBlank();

        RunResult result = runCli(root, "--version");

        assertThat(result.exitCode()).isZero();
        assertThat(result.output())
                .isEqualTo("jcoding-automation " + buildVersion + System.lineSeparator());
        assertThat(Files.readAllBytes(config)).isEqualTo(configBefore);
        assertThat(Files.readAllBytes(jobControl)).isEqualTo(jobControlBefore);
        assertThat(root.resolve("state")).doesNotExist();
        assertThat(root.resolve("logs")).doesNotExist();
        try (Stream<Path> paths = Files.walk(root)) {
            List<Path> files = paths.filter(Files::isRegularFile).sorted().toList();
            assertThat(files).containsExactly(config, jobControl);
        }
    }

    @Test
    void normalInvocationStillLoadsConfigurationAndHonorsJobControl(@TempDir Path root)
            throws IOException {
        Path configDir = Files.createDirectories(root.resolve("config"));
        Files.writeString(configDir.resolve("config.json"), """
                {
                  "repository": {"local_path": "repo", "owner": "owner", "name": "repo"},
                  "epic": {"number": 1},
                  "codex": {"executable": "codex", "model": "test-model"},
                  "automation": {"dry_run": true}
                }
                """);
        Files.writeString(configDir.resolve("job-control.json"), "{\"job_start\": false}");

        RunResult result = runCli(root);

        assertThat(result.exitCode()).isZero();
        assertThat(root.resolve("state")).doesNotExist();
    }

    @Test
    void normalInvocationStillValidatesConfiguration(@TempDir Path root) throws IOException {
        Path configDir = Files.createDirectories(root.resolve("config"));
        Files.writeString(configDir.resolve("config.json"), "{not valid json");

        RunResult result = runCli(root);

        assertThat(result.exitCode()).isEqualTo(1);
        assertThat(root.resolve("state")).doesNotExist();
    }

    @Test
    void parseArgsReadsOverridesAndForceRun() {
        Controller.Options options = Controller.parseArgs(new String[] {
                "--config", "custom/config.json", "--force-run", "--prompt", "prompts/verify.md"});
        assertThat(options.configPath()).isEqualTo(Path.of("custom/config.json"));
        assertThat(options.prompt()).isEqualTo("prompts/verify.md");
        assertThat(options.forceRun()).isTrue();
    }

    @Test
    void parseArgsDefaultsToJsonConfig() {
        Controller.Options options = Controller.parseArgs(new String[] {});
        assertThat(options.configPath()).isEqualTo(Path.of("config/config.json"));
        assertThat(options.jobControlPath()).isEqualTo(Path.of("config/job-control.json"));
        assertThat(options.forceRun()).isFalse();
    }

    private static RunResult runCli(Path root, String... args) {
        String previousRoot = System.getProperty("codex.automation.root");
        PrintStream previousOut = System.out;
        ByteArrayOutputStream output = new ByteArrayOutputStream();
        PrintStream capture = new PrintStream(output, true, StandardCharsets.UTF_8);
        try {
            System.setProperty("codex.automation.root", root.toString());
            System.setOut(capture);
            int exitCode = Controller.run(args);
            capture.flush();
            return new RunResult(exitCode, output.toString(StandardCharsets.UTF_8));
        } finally {
            System.setOut(previousOut);
            capture.close();
            if (previousRoot == null) {
                System.clearProperty("codex.automation.root");
            } else {
                System.setProperty("codex.automation.root", previousRoot);
            }
        }
    }
}
