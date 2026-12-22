class C
{
    void M()
    {
        int i = 0;

        #region region one
        if (i == 0)
        {
            goto label0;
        }
        else if (i == 1)
        {
            goto label1;
        }
        #endregion

    label0:
        return;
    label1:
        return;
    }
}