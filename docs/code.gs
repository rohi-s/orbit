function onEdit(e) {
  const sheet = e.range.getSheet();
  const row = e.range.getRow();
  const col = e.range.getColumn();
  const ss = e.source;

  const helper = ss.getSheetByName('HELPER');

  // CONFIG — your original columns
  const WORKOUT_SHEET = 'WORKOUT_LOG';
  const DATE_COL = 1;      // A
  const MUSCLE_COL = 2;    // B
  const EXERCISE_COL = 3;  // C
  const SET_COL = 4;       // D
  const REPS_COL = 5;      // E
  const WEIGHT_COL = 6;    // F
  const NOTES_COL = 7;     // G  ← was Unnamed:7, now labelled Notes
  const PR_COL = 9;        // I  ← your existing PR display cell (I1)

  // Ignore header row
  if (row === 1) return;


  // ─────────────────────────────────────────────
  // YOUR ORIGINAL: AUTO DATE STAMP
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col >= MUSCLE_COL && col <= 6) {
    const dateCell = sheet.getRange(row, DATE_COL);
    if (!dateCell.getValue()) {
      dateCell.setValue(new Date());
    }
  }


  // ─────────────────────────────────────────────
  // YOUR ORIGINAL: DYNAMIC DROPDOWN via HELPER
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col === MUSCLE_COL) {
    helper.getRange('A2').setValue(e.range.getValue());
    sheet.getRange(row, EXERCISE_COL).clearContent();
  }

  // EXERCISE_VIEW dropdown (your original)
  if (sheet.getName() === 'EXERCISE_VIEW' && row === 2 && col === 4) {
    helper.getRange('A2').setValue(e.range.getValue());
    sheet.getRange(row, 6).clearContent();
  }


  // ─────────────────────────────────────────────
  // YOUR ORIGINAL: AUTO-FILL EXERCISE DOWN (3 rows)
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col === EXERCISE_COL && row >= 2) {
    const value = e.range.getValue();
    if (!value) return;

    const FILL_ROWS = 3;
    const target = sheet.getRange(row + 1, EXERCISE_COL, FILL_ROWS - 1, 1);
    target.setValue(value);
  }


  // ─────────────────────────────────────────────
  // YOUR ORIGINAL: AUTO-FILL MUSCLE DOWN (6 rows)
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col === MUSCLE_COL && row >= 2) {
    const value = e.range.getValue();
    if (!value) return;

    const FILL_ROWS = 6;
    const target = sheet.getRange(row + 1, MUSCLE_COL, FILL_ROWS - 1, 1);
    target.setValue(value);
  }


  // ─────────────────────────────────────────────
  // YOUR ORIGINAL: PR DISPLAY IN I1
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col === EXERCISE_COL && row >= 2) {
    const exercise = e.range.getValue();
    const prCell = sheet.getRange('I1');

    if (!exercise) {
      prCell.setValue("PR = —");
    } else {
      const data = sheet.getRange(2, EXERCISE_COL, sheet.getLastRow() - 1, 4).getValues();
      let max = 0;
      for (let i = 0; i < data.length; i++) {
        const ex = data[i][0];
        const wt = data[i][3];
        if (ex === exercise && typeof wt === 'number') {
          if (wt > max) max = wt;
        }
      }
      prCell.setValue(max > 0
        ? `PR = ${max} (${exercise})`
        : `PR = — (${exercise})`);
    }
  }



  // ─────────────────────────────────────────────
  // NEW: LAST SESSION WEIGHT HINT in Notes (H)
  // When exercise selected, pre-fill last weight
  // Only fills if Notes cell is empty
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col === EXERCISE_COL && row >= 2) {
    const exercise = e.range.getValue();
    if (!exercise) return;

    const lastRow = sheet.getLastRow();
    if (lastRow < 2) return;

    const data = sheet.getRange(2, 1, lastRow - 1, WEIGHT_COL).getValues();
    const today = new Date().toDateString();
    let lastWeight = null;

    for (let i = data.length - 1; i >= 0; i--) {
      const ex  = data[i][EXERCISE_COL - 1];
      const wt  = data[i][WEIGHT_COL - 1];
      const dt  = data[i][DATE_COL - 1];
      if (ex === exercise && typeof wt === 'number' && wt > 0) {
        const rowDate = dt ? new Date(dt).toDateString() : null;
        if (rowDate !== today) {
          lastWeight = wt;
          break;
        }
      }
    }

    if (lastWeight !== null) {
      const notesCell = sheet.getRange(row, NOTES_COL);
      if (!notesCell.getValue()) {
        notesCell.setValue('Last: ' + lastWeight + 'kg');
        notesCell.setFontColor('#888888');
        notesCell.setFontStyle('italic');
      }
    }
  }



  // ─────────────────────────────────────────────
  // NEW: PR DETECTION — green highlight in col I
  // Fires when weight (F) is entered
  // Works alongside your existing I1 PR display
  // ─────────────────────────────────────────────
  if (sheet.getName() === WORKOUT_SHEET && col === WEIGHT_COL && row >= 2) {
    const weight   = e.range.getValue();
    const exercise = sheet.getRange(row, EXERCISE_COL).getValue();
    if (!exercise || typeof weight !== 'number') return;

    const lastRow = sheet.getLastRow();
    if (lastRow < 2) return;

    const data = sheet.getRange(2, EXERCISE_COL, lastRow - 1, 4).getValues();
    let maxPrev = 0;
    for (let i = 0; i < data.length; i++) {
      const ex = data[i][0];
      const wt = data[i][3];
      // Skip current row to compare against historical max
      if (ex === exercise && typeof wt === 'number' && (row - 2) !== i) {
        if (wt > maxPrev) maxPrev = wt;
      }
    }

    const prFlagCell = sheet.getRange(row, PR_COL);
    if (weight > maxPrev) {
      prFlagCell.setValue('PR!');
      prFlagCell.setBackground('#C8E6C9');
      prFlagCell.setFontColor('#1B5E20');
      prFlagCell.setFontWeight('bold');
      // Also update I1 display (your original)
      sheet.getRange('I1').setValue(`PR = ${weight} (${exercise})`);
    } else {
      prFlagCell.clearContent();
      prFlagCell.setBackground(null);
      prFlagCell.setFontColor(null);
      prFlagCell.setFontWeight('normal');
    }
  }



}