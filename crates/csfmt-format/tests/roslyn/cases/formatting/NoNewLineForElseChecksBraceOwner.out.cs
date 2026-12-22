class Class
{
    void Method()
    {
        if (true)
            for (int i = 0; i < 10; i++) {
                Method();
            }
        else
            return;
    }
}