package com.jcoding.workflow;

import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

/** Build-generated application version reported by the CLI. */
final class ApplicationVersion {

    static final String COMMAND_NAME = "jcoding-automation";

    private static final String RESOURCE = "/com/jcoding/workflow/version.txt";

    private ApplicationVersion() {
    }

    static String load() {
        try (InputStream source = ApplicationVersion.class.getResourceAsStream(RESOURCE)) {
            if (source == null) {
                throw new IllegalStateException("Missing application version resource");
            }
            String version = new String(source.readAllBytes(), StandardCharsets.UTF_8).strip();
            if (version.isEmpty()) {
                throw new IllegalStateException("Blank application version resource");
            }
            return version;
        } catch (IOException exc) {
            throw new IllegalStateException("Unable to read application version resource", exc);
        }
    }
}
