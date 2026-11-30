// Run with the restricted comments.yaml blueprint, without credentials or network.
import drive from "@submilli/google-drive";

function main(): string {
    // Allowed targets reach the package secret sentinel.
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.listComments("allowed-file"); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.getComment("allowed-file", "c1"); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.createComment("allowed-file", { content: "Looks good" }); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.updateComment("allowed-file", "c1", "Updated"); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.deleteComment("allowed-file", "c1"); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.createReply("allowed-file", "c1", { action: "resolve" }); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.updateReply("allowed-file", "c1", "r1", "Fixed"); });
    deniedAt("secrets.get", "@submilli/google-drive", () => { drive.deleteReply("allowed-file", "c1", "r1"); });

    // Out-of-scope targets are denied at main across every checked field before secrets.get.
    deniedAt("submilli/google-drive.listComments", "main", () => { drive.listComments("other-file"); });
    deniedAt("submilli/google-drive.getComment", "main", () => { drive.getComment("other-file", "c1"); });
    deniedAt("submilli/google-drive.getComment", "main", () => { drive.getComment("allowed-file", "c2"); });
    deniedAt("submilli/google-drive.createComment", "main", () => { drive.createComment("other-file", { content: "Nope" }); });
    deniedAt("submilli/google-drive.updateComment", "main", () => { drive.updateComment("other-file", "c1", "Nope"); });
    deniedAt("submilli/google-drive.updateComment", "main", () => { drive.updateComment("allowed-file", "c2", "Nope"); });
    deniedAt("submilli/google-drive.deleteComment", "main", () => { drive.deleteComment("other-file", "c1"); });
    deniedAt("submilli/google-drive.deleteComment", "main", () => { drive.deleteComment("allowed-file", "c2"); });
    deniedAt("submilli/google-drive.createReply", "main", () => { drive.createReply("other-file", "c1", { content: "Nope" }); });
    deniedAt("submilli/google-drive.createReply", "main", () => { drive.createReply("allowed-file", "c2", { content: "Nope" }); });
    deniedAt("submilli/google-drive.updateReply", "main", () => { drive.updateReply("other-file", "c1", "r1", "Nope"); });
    deniedAt("submilli/google-drive.updateReply", "main", () => { drive.updateReply("allowed-file", "c2", "r1", "Nope"); });
    deniedAt("submilli/google-drive.updateReply", "main", () => { drive.updateReply("allowed-file", "c1", "r2", "Nope"); });
    deniedAt("submilli/google-drive.deleteReply", "main", () => { drive.deleteReply("other-file", "c1", "r1"); });
    deniedAt("submilli/google-drive.deleteReply", "main", () => { drive.deleteReply("allowed-file", "c2", "r1"); });
    deniedAt("submilli/google-drive.deleteReply", "main", () => { drive.deleteReply("allowed-file", "c1", "r2"); });

    // Invalid inputs fail BEFORE capability check (tested against denied targets to prove ordering).
    failsWith("invalid_id", () => { drive.listComments(".."); });
    failsWith("invalid_id", () => { drive.listComments("https://docs.google.com/document/d/abc/edit"); });
    failsWith("invalid_id", () => { drive.getComment("other-file", "c/1"); });
    failsWith("invalid_id", () => { drive.deleteReply("other-file", "c2", "."); });
    failsWith("invalid_limit", () => { drive.listComments("other-file", { limit: 0 }); });
    failsWith("invalid_limit", () => { drive.listComments("other-file", { limit: 1.5 }); });
    failsWith("invalid_comment", () => { drive.createComment("other-file", { content: "   " }); });
    failsWith("invalid_reply", () => { drive.createReply("other-file", "c2", {}); });
    failsWith("invalid_reply", () => { drive.createReply("other-file", "c2", { content: "  ", action: "resolve" }); });

    return "comment policy checks passed";
}

function deniedAt(capability: string, caller: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: PermissionDeniedError) {
        outcome = error.caller + " denied at " + error.capability;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    const expected = caller + " denied at " + capability;
    assert(outcome === expected, "expected " + expected + ", got " + outcome);
}

function failsWith(code: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: drive.DriveError) {
        outcome = error.code;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    assert(outcome === code, "expected DriveError " + code + ", got " + outcome);
}
