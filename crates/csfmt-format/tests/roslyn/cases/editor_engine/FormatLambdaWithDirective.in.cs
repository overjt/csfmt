namespace N
{
    public class C
    {
        protected void Render()
        {
            if (outer)
            {
                    M(() =>
                        {
#nullable enable
                               if (inner)
                                    {
                                    }
                                }
                        );
                }
        }
    }
}