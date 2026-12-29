package com.jcoding.workflow;

import static org.assertj.core.api.Assertions.assertThat;

import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;

/** Runs the versioned model-gateway contract against the legacy Python oracle. */
class ModelGatewayContractTest {
    private static final Path GATEWAY = Path.of("src/main/resources/isolation/model_gateway.py");
    private static final Path FIXTURES = Path.of("contracts/model-gateway/v1/gateway-contract.json");
    private static final Path DRIVER = Path.of("scripts/tests/model_gateway_contract.py");

    @Test void pythonGatewayPassesVersionedOfflineSecurityAndQuotaContract() throws Exception {
        assertThat(GATEWAY).isRegularFile();
        assertThat(FIXTURES).isRegularFile();
        assertThat(DRIVER).isRegularFile();

        ProcessBuilder builder = new ProcessBuilder(List.of(
                "python3", DRIVER.toString(), "--gateway", GATEWAY.toString(),
                "--fixtures", FIXTURES.toString()));
        builder.redirectErrorStream(true);
        Process process = builder.start();
        boolean finished = process.waitFor(60, TimeUnit.SECONDS);
        if (!finished) {
            process.destroyForcibly();
            process.waitFor(5, TimeUnit.SECONDS);
        }
        String output = new String(process.getInputStream().readAllBytes(), StandardCharsets.UTF_8);

        assertThat(finished).as("contract driver timed out").isTrue();
        assertThat(process.exitValue()).as(output).isZero();
        assertThat(output)
                .contains("Model gateway contract passed: 6 origin, 6 resolver, 12 scenarios, "
                        + "2 production-entrypoint cases")
                .doesNotContain("contract-provider-secret-8d3e7b2c", "contract-run-token-42f5c9a1");
    }
}
