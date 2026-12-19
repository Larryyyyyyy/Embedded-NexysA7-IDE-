.altmacro
.macro SAVE_SN n
    .if \n <= 8
        st.d $s\n, $a0, (\n+2)*8
    .elseif \n == 9
        st.d $fp, $a0, (\n+2)*8
    .else
        st.d $zero, $a0, (\n+2)*8
    .endif
.endm
.macro LOAD_SN n
    .if \n <= 8
        ld.d $s\n, $a1, (\n+2)*8
    .elseif \n == 9
        ld.d $fp, $a1, (\n+2)*8
    .endif
.endm
    .section .text
    .globl __switch
    .align 4
__switch:
    # __switch(
    #     current_task_cx_ptr: *mut TaskContext,
    #     next_task_cx_ptr: *const TaskContext
    # )
    # save kernel stack of current task
    st.d $sp, $a0, 8
    # save ra & s0~s8/fp of current execution
    st.d $ra, $a0, 0
    .set n, 0
    .rept 12
        SAVE_SN %n
        .set n, n + 1
    .endr
    # restore ra & s0~s8/fp of next execution (s[10..11] unused on LA)
    ld.d $ra, $a1, 0
    .set n, 0
    .rept 10
        LOAD_SN %n
        .set n, n + 1
    .endr
    # restore kernel stack of next task
    ld.d $sp, $a1, 8
    jirl $zero, $ra, 0
