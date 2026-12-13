// Common dialogs must be opened, presented and closed on the UI thread.
#include <psp2/message_dialog.h>
#include <psp2/kernel/processmgr.h>
#include <psp2/appmgr.h>

int lg_dialog_start(const char *text, int question, int progress) {
    SceMsgDialogParam params;
    SceMsgDialogUserMessageParam message = {0};
    SceMsgDialogProgressBarParam bar = {0};
    sceMsgDialogParamInit(&params);
    if (progress) {
        bar.barType = SCE_MSG_DIALOG_PROGRESSBAR_TYPE_PERCENTAGE;
        bar.msg = (const SceChar8 *)text;
        params.mode = SCE_MSG_DIALOG_MODE_PROGRESS_BAR;
        params.progBarParam = &bar;
    } else {
        message.msg = (const SceChar8 *)text;
        message.buttonType = question ? SCE_MSG_DIALOG_BUTTON_TYPE_YESNO : SCE_MSG_DIALOG_BUTTON_TYPE_OK;
        params.mode = SCE_MSG_DIALOG_MODE_USER_MSG;
        params.userMsgParam = &message;
    }
    return sceMsgDialogInit(&params) == 0;
}

int lg_dialog_running(void) {
    return sceMsgDialogGetStatus() == SCE_COMMON_DIALOG_STATUS_RUNNING;
}

int lg_dialog_finish(void) {
    SceMsgDialogResult answer = {0};
    int yes = sceMsgDialogGetStatus() == SCE_COMMON_DIALOG_STATUS_FINISHED &&
              sceMsgDialogGetResult(&answer) == 0 &&
              answer.result == SCE_COMMON_DIALOG_RESULT_OK &&
              answer.buttonId == SCE_MSG_DIALOG_BUTTON_ID_YES;
    return sceMsgDialogTerm() == 0 && yes;
}

void lg_dialog_progress(unsigned value, const char *change) {
    sceKernelPowerTick(SCE_KERNEL_POWER_TICK_DISABLE_AUTO_SUSPEND);
    if (!lg_dialog_running()) return;
    if (change) sceMsgDialogProgressBarSetMsg(SCE_MSG_DIALOG_PROGRESSBAR_TARGET_BAR_DEFAULT,
                                             (const SceChar8 *)change);
    sceMsgDialogProgressBarSetValue(SCE_MSG_DIALOG_PROGRESSBAR_TARGET_BAR_DEFAULT, value);
}

void lg_dialog_close(void) {
    if (lg_dialog_running() && sceMsgDialogClose() < 0)
        sceMsgDialogAbort();
}

int lg_restart(void) {
    if (sceAppMgrLoadExec("app0:eboot.bin", NULL, NULL) >= 0)
        return 1;
    return sceAppMgrLaunchAppByUri(0xfffff, "psgm:play?titleid=ALICELG01") >= 0;
}
