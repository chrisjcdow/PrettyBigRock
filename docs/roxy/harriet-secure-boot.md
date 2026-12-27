# Harriet: does a real PC's Secure Boot accept our loader? (optional)

What it shows (docs/design/0043-m8-tests-stages-and-release.md, section 4): firmware that isn't
QEMU's checks our signature and accepts it. Nothing waits for this visit.

**What it touches.** One thing on Harriet changes: the firmware's list of who may sign what it
starts ("db") gains a certificate, and loses it again at the end. PrettyBigRock runs from the
stick. It has no NVMe driver, so an NVMe disk is invisible to it, and it never writes to another
system's internal disk.

**Remove the certificate the same day.** Its key was made for this and kept nowhere, so nobody can
sign anything more with it. But the stick is a development build, whose loader starts any system signed
with the public test keys. While the certificate is there, anyone holding a copy of that loader could
start what they like on Harriet. Don't pass the stick or its image on.

## Before

1. On Impala: `cargo xtask secure-boot-trial`. It makes `build/secure-boot-trial/` with
   `secure-boot-trial.img` and `secure-boot-trial.cer`, after trying them in QEMU. Each run makes a
   new key, so the two files must come from the same run.
2. In Windows on Harriet: have **BitLocker's recovery key** at hand (at
   account.microsoft.com/devices/recoverykey, looked at from another device), and suspend BitLocker:
   Control Panel, BitLocker Drive Encryption, **Suspend protection**. Changing Secure Boot's lists
   otherwise makes Windows ask for that key.
3. Write the image to a stick of 1 GB or more, with only that stick plugged in.
4. In the firmware's setup screen, find Secure Boot and its keys. Take a photo of each screen before
   changing it, and find the entry called something like **Restore factory keys**: that is the way back
   if anything goes wrong. If the firmware has no way to add a key to "db", stop here: that is a result
   too.

## The test

1. **Without the certificate**: Secure Boot on, start from the stick. The firmware should refuse it.
   A photo of what it says, please.
2. **Add the certificate** to the **db** list ("Authorized Signatures"): *append*, don't replace. The
   file is `PBRBOOT.CER`, in the first folder of the stick. Leave PK, KEK and dbx alone.
3. **Start from the stick again.** The loader should say "Secure Boot is on.", and the desktop should
   come up. A photo, please. The keyboard and mouse may not work there (there is no USB 3 driver yet):
   hold the power button to turn it off.

## Afterwards

1. In the setup screen, take the certificate out of db: it is called "PrettyBigRock Secure Boot TRIAL:
   remove after the test". If the firmware can't remove a single one, use **Restore factory keys**.
2. Start from the stick once more: it should be refused again, which shows that the certificate is gone.
3. Start Windows, and turn BitLocker back on (**Resume protection**).
